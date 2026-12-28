use super::imports::{set_leaves, MessageRows, NewMessage};
use super::*;
use crate::models::ParameterOverrides;
use sqlx::Row;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryQuery {
    pub query: Option<String>,
    pub archived: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub conversations: Vec<ConversationSummary>,
    pub total: i64,
    pub has_more: bool,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationPatch {
    pub title: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub settings: Option<ParameterOverrides>,
    pub archived: Option<bool>,
    pub pinned: Option<bool>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkResult {
    pub attachments: Vec<AttachmentMeta>,
    pub conversation: Conversation,
    pub draft: String,
    pub settings: Value,
}

/// Portable, bounded interchange. Import ignores old IDs and never accepts owners,
/// pending generations, sessions, or provider configuration from a document.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChatArchive {
    pub format: String,
    pub version: u32,
    pub conversations: Vec<ArchivedChat>,
    /// Names of attached files too large to export, each named in its message instead.
    #[serde(default, rename = "leftOut", skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchivedChat {
    pub title: String,
    pub model: String,
    pub reasoning_effort: ReasoningEffort,
    #[serde(default)]
    pub settings: ParameterOverrides,
    #[serde(default)]
    pub messages: Vec<ArchivedMessage>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchivedMessage {
    pub role: String,
    #[serde(default)]
    pub attachments: Vec<attachments::ArchivedAttachment>,
    pub content: String,
    #[serde(default)]
    pub reasoning_content: String,
    pub status: String,
    pub settings: Option<Value>,
    pub usage: Option<Value>,
    pub finish_reason: Option<String>,
    pub error_message: Option<String>,
}
pub const ARCHIVE_BYTES: usize = 10 * 1024 * 1024;
/// What a reply's usage holds: whole-number counts and timings, and measured amounts.
/// An import keeps these and leaves out anything else.
const USAGE_COUNTS: [&str; 8] = [
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "last_prompt_tokens",
    "last_completion_tokens",
    "generation_ms",
    "first_token_ms",
    "steps",
];
const USAGE_MEASURES: [&str; 2] = ["energy_wh", "co2_g"];
/// Conversations per export, import, or bulk history action.
pub const MAX_ARCHIVE_CONVERSATIONS: usize = 50;

/// A search with each quoted phrase replaced by a word of its own, as
/// `websearch_to_tsquery` reads quotes: an unclosed quote runs to the end, a quote
/// also separates words, and a phrase with no word in it is left out. A word with a
/// separator inside it (`gpt-oss`, `run_experiment`) counts as a phrase: PostgreSQL
/// reads it as several words that follow each other.
#[derive(Debug, PartialEq)]
struct Phrased {
    query: String,
    phrases: Vec<String>,
    words: Vec<String>,
}

impl Phrased {
    fn from(query: &str) -> Self {
        // A stand-in no word of the search contains.
        let lower = query.to_lowercase();
        let mut stem = String::from("oblethphrase");
        while lower.contains(&stem) {
            stem.push('x');
        }
        let mut out = Phrased {
            query: String::new(),
            phrases: vec![],
            words: vec![],
        };
        for (i, part) in query.split('"').enumerate() {
            if i % 2 == 0 {
                for piece in part.split_inclusive(char::is_whitespace) {
                    let word = piece.trim_end();
                    match joined(word) {
                        Some(core) => {
                            out.query.push_str(&word[..word.len() - core.len()]);
                            out.stand_in(&stem, core);
                        }
                        None => out.query.push_str(piece),
                    }
                }
            } else if part.chars().any(char::is_alphanumeric) {
                out.stand_in(&stem, part);
            } else {
                out.query.push(' ');
            }
        }
        out
    }

    /// Puts a word of its own in the search for `phrase`.
    fn stand_in(&mut self, stem: &str, phrase: &str) {
        let word = format!("{stem}{}", self.words.len());
        // `-"a b"` stays a negation.
        if !self.query.ends_with('-') {
            self.query.push(' ');
        }
        self.query.push_str(&word);
        self.query.push(' ');
        self.phrases.push(phrase.to_owned());
        self.words.push(word);
    }
}

/// A word from its first letter or digit on, when it has something else between its
/// letters and digits.
fn joined(word: &str) -> Option<&str> {
    let core = &word[word.find(char::is_alphanumeric)?..];
    let inside = core.trim_end_matches(|c: char| !c.is_alphanumeric());
    inside
        .contains(|c: char| !c.is_alphanumeric())
        .then_some(core)
}

impl Store {
    pub async fn history(&self, owner: Uuid, q: HistoryQuery) -> Result<HistoryPage, ApiError> {
        let query = q.query.unwrap_or_default().trim().to_owned();
        if query.chars().count() > 200 || query.contains('\0') {
            return Err(ApiError::bad("Search must be at most 200 characters"));
        }
        let archived = match q.archived.as_deref().unwrap_or("false") {
            "true" => Some(true),
            "false" => Some(false),
            "all" => None,
            _ => return Err(ApiError::bad("Archived must be true, false, or all")),
        };
        let limit = q.limit.unwrap_or(50);
        let offset = q.offset.unwrap_or(0);
        if !(1..=100).contains(&limit) || !(0..=1000).contains(&offset) {
            return Err(ApiError::bad(
                "Use a page size of 1–100 and offset of 0–1000",
            ));
        }
        // Search runs without the user's row lock, which checkpoints and turn
        // completion take under their own short timeouts. Recover first, separately.
        let mut tx = self.owner_transaction(owner).await?;
        recover_expired_in(&mut tx, owner).await?;
        tx.commit().await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        // Never create a full-message tsvector: valid stored messages can exceed
        // PostgreSQL's vector-size limit. Each hits branch is gated on the query
        // shape and runs once, not per conversation. A single term or a single
        // quoted phrase matches the overlapping chunk vectors in one join that can
        // use the GIN index. Other queries are judged per message: each quoted
        // phrase stands as one word ($4, with the phrases in $5 and their words in
        // $6), and a bounded vector gathers the query words found in the message's
        // chunks plus the words of the phrases found whole in one chunk, so
        // AND/OR/NOT hold across chunks while a phrase's words stay adjacent. Only
        // messages with a hit can match unless an empty vector satisfies the query
        // (pure negation). Words are looked up in the searcher's own messages'
        // chunks, by message id, never in every user's. Lexeme-free queries match
        // substrings.
        let phrased = Phrased::from(&query);
        let matching = "WITH owned AS (
              SELECT id FROM conversations WHERE owner_id=$1 AND NOT temporary AND ($3::boolean IS NULL OR archived=$3)
            ), hits AS (
              SELECT m.conversation_id FROM messages m JOIN owned o ON o.id=m.conversation_id
                WHERE $2<>'' AND numnode(websearch_to_tsquery('simple',$2))=0
                  AND strpos(lower(m.content),lower($2))>0
              UNION ALL
              SELECT m.conversation_id FROM message_search_chunks s
                JOIN messages m ON m.id=s.message_id JOIN owned o ON o.id=m.conversation_id
                WHERE numnode(websearch_to_tsquery('simple',$2))>0
                  AND numnode(websearch_to_tsquery('simple',$4))=1
                  AND s.document @@ websearch_to_tsquery('simple',$2)
              UNION ALL
              SELECT m.conversation_id FROM messages m JOIN owned o ON o.id=m.conversation_id
                WHERE numnode(websearch_to_tsquery('simple',$4))>1
                  AND (''::tsvector @@ websearch_to_tsquery('simple',$4) OR EXISTS(
                    SELECT 1 FROM unnest(tsvector_to_array(to_tsvector('simple',$4))) AS words(lexeme)
                      JOIN message_search_chunks s ON s.message_id=m.id
                        AND s.document @@ plainto_tsquery('simple',words.lexeme)
                      WHERE words.lexeme <> ALL($6::text[])) OR EXISTS(
                    SELECT 1 FROM unnest($5::text[]) AS p(phrase)
                      JOIN message_search_chunks s ON s.message_id=m.id
                        AND s.document @@ phraseto_tsquery('simple',p.phrase)))
                  AND array_to_tsvector(ARRAY(
                    SELECT lexeme FROM unnest(tsvector_to_array(to_tsvector('simple',$4))) AS words(lexeme)
                    WHERE lexeme <> ALL($6::text[]) AND EXISTS(SELECT 1 FROM message_search_chunks s
                      WHERE s.message_id=m.id AND s.document @@ plainto_tsquery('simple',lexeme))
                    UNION ALL
                    SELECT p.word FROM unnest($5::text[],$6::text[]) AS p(phrase,word)
                    WHERE EXISTS(SELECT 1 FROM message_search_chunks s
                      WHERE s.message_id=m.id AND s.document @@ phraseto_tsquery('simple',p.phrase))
                  )) @@ websearch_to_tsquery('simple',$4)
            )";
        let filter = "id IN (SELECT id FROM owned) AND ($2='' OR strpos(lower(title),lower($2))>0
            OR id IN (SELECT conversation_id FROM hits))";
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{matching} SELECT {SUMMARY},COUNT(*) OVER () AS total FROM conversations WHERE {filter}
             ORDER BY pinned DESC,updated_at DESC,id LIMIT $7 OFFSET $8"
        )))
        .bind(owner)
        .bind(&query)
        .bind(archived)
        .bind(&phrased.query)
        .bind(&phrased.phrases)
        .bind(&phrased.words)
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await
        .map_err(search_error)?;
        let total: i64 = match rows.first() {
            Some(row) => row.try_get("total")?,
            None if offset == 0 => 0,
            // A page past the end has no row to carry the window count.
            None => sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "{matching} SELECT COUNT(*) FROM conversations WHERE {filter}"
            )))
            .bind(owner)
            .bind(&query)
            .bind(archived)
            .bind(&phrased.query)
            .bind(&phrased.phrases)
            .bind(&phrased.words)
            .fetch_one(&mut *tx)
            .await
            .map_err(search_error)?,
        };
        let conversations = rows
            .iter()
            .map(ConversationSummary::from_row)
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(HistoryPage {
            conversations,
            total,
            has_more: offset + limit < total,
        })
    }

    pub async fn patch(
        &self,
        owner: Uuid,
        id: Uuid,
        patch: ConversationPatch,
    ) -> Result<Conversation, ApiError> {
        if let Some(title) = &patch.title {
            validate_title(title)?;
        }
        if let Some(settings) = &patch.settings {
            settings.validate()?;
        }
        let mut tx = self.owner_transaction(owner).await?;
        recover_expired_in(&mut tx, owner).await?;
        let original = read_conversation(&mut tx, owner, id).await?;
        let active: Option<Uuid> = sqlx::query_scalar(
            "SELECT active_generation FROM conversations WHERE id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if active.is_some()
            && (patch.settings.is_some()
                || patch.reasoning_effort.is_some()
                || patch.archived == Some(true))
        {
            return Err(ApiError::conflict("Stop the response before changing generation settings or archiving this conversation"));
        }
        let mut settings = original.settings;
        if let Some(p) = patch.settings {
            for (k, v) in json!(p).as_object().unwrap() {
                settings[k] = v.clone();
            }
        }
        if let Some(effort) = patch.reasoning_effort {
            settings["reasoningEffort"] = json!(effort);
        }
        let effort = settings
            .get("reasoningEffort")
            .and_then(Value::as_str)
            .unwrap_or(&original.reasoning_effort);
        sqlx::query("UPDATE conversations SET title=COALESCE($3,title),reasoning_effort=$4,settings=$5,archived=COALESCE($6,archived),pinned=COALESCE($7,pinned),updated_at=clock_timestamp() WHERE id=$1 AND owner_id=$2")
            .bind(id).bind(owner).bind(patch.title.as_deref().map(str::trim)).bind(effort).bind(&settings).bind(patch.archived).bind(patch.pinned)
            .execute(&mut *tx).await?;
        if patch.archived == Some(false) {
            seen_by_restoring(&mut tx, owner, &[id]).await?;
        }
        let conversation = read_conversation(&mut tx, owner, id).await?;
        tx.commit().await?;
        Ok(conversation)
    }

    pub async fn fork_turn(
        &self,
        owner: Uuid,
        id: Uuid,
        message: Uuid,
        mode: &str,
        edited: Option<&str>,
    ) -> Result<ForkResult, ApiError> {
        if !matches!(mode, "edit" | "regenerate") {
            return Err(ApiError::bad("Choose edit or regenerate"));
        }
        if edited.is_some_and(|s| {
            s.trim().is_empty() || s.chars().count() > MAX_USER_MESSAGE_CHARS || s.contains('\0')
        }) {
            return Err(ApiError::bad(
                "Messages must contain 1 to 12,000 characters",
            ));
        }
        let mut tx = self.owner_transaction(owner).await?;
        recover_expired_in(&mut tx, owner).await?;
        let original = read_conversation(&mut tx, owner, id).await?;
        refuse_temporary(&original, "branched")?;
        if original.messages.iter().any(|m| m.status == "pending") {
            return Err(ApiError::conflict(
                "Stop the response before editing or retrying it",
            ));
        }
        require_conversation_capacity(&mut tx, owner).await?;
        let selected = original
            .messages
            .iter()
            .position(|m| m.id == message)
            .ok_or_else(ApiError::not_found)?;
        let user_index = if mode == "edit" {
            if original.messages[selected].role != "user" {
                return Err(ApiError::bad("Select a user message to edit"));
            }
            selected
        } else {
            (0..=selected)
                .rev()
                .find(|&i| original.messages[i].role == "user")
                .ok_or_else(ApiError::not_found)?
        };
        let draft = edited
            .unwrap_or(&original.messages[user_index].content)
            .to_owned();
        let snapshot = original
            .messages
            .get(user_index + 1)
            .and_then(|m| m.settings.as_ref());
        let mut settings = snapshot
            .cloned()
            .unwrap_or_else(|| original.settings.clone());
        // A reply's record also says which model wrote it, that Auto chose it and why,
        // and whether it was compared. The new chat takes its parameters only.
        if let Some(map) = settings.as_object_mut() {
            map.retain(|key, _| crate::models::PARAMETER_KEYS.contains(&key.as_str()));
        }
        let parameters: ParameterOverrides =
            serde_json::from_value(settings.clone()).map_err(|_| ApiError::internal())?;
        parameters.validate()?;
        let new_id = Uuid::new_v4();
        // The new chat carries what the old one read from a folder, and the mark with it.
        sqlx::query("INSERT INTO conversations(id,owner_id,title,model,reasoning_effort,settings,parent_id,branch_point_id,folder_read_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,(SELECT folder_read_at FROM conversations WHERE id=$9))")
            .bind(new_id).bind(owner).bind(&original.title).bind(&original.model).bind(&original.reasoning_effort).bind(&settings)
            .bind(original.parent_id.unwrap_or(id)).bind(original.messages[user_index].id).bind(id).execute(&mut *tx).await?;
        let selected = original.messages[..user_index]
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>();
        copy_selected_messages(&mut tx, id, new_id, &selected, None).await?;
        let conversation = read_conversation(&mut tx, owner, new_id).await?;
        tx.commit().await?;
        Ok(ForkResult {
            attachments: original.messages[user_index].attachments.clone(),
            conversation,
            draft,
            settings,
        })
    }

    pub async fn branches(
        &self,
        owner: Uuid,
        id: Uuid,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        let mut tx = self.owner_transaction(owner).await?;
        let original = read_conversation(&mut tx, owner, id).await?;
        let root = original.parent_id.unwrap_or(id);
        let rows=sqlx::query_as::<_,ConversationSummary>(sqlx::AssertSqlSafe(format!("SELECT {SUMMARY} FROM conversations WHERE owner_id=$1 AND (id=$2 OR parent_id=$2) ORDER BY created_at,id LIMIT 100")))
            .bind(owner).bind(root).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn bulk(&self, owner: Uuid, ids: &[Uuid], action: &str) -> Result<(), ApiError> {
        validate_ids(ids)?;
        if !matches!(action, "archive" | "unarchive" | "delete") {
            return Err(ApiError::bad("Unknown history action"));
        }
        let mut tx = self.owner_transaction(owner).await?;
        recover_expired_in(&mut tx, owner).await?;
        let rows:Vec<Option<Uuid>>=sqlx::query_scalar("SELECT active_generation FROM conversations WHERE owner_id=$1 AND id=ANY($2) FOR UPDATE")
            .bind(owner).bind(ids).fetch_all(&mut *tx).await?;
        if rows.len() != ids.len() {
            return Err(ApiError::not_found());
        }
        if rows.iter().any(Option::is_some) {
            return Err(ApiError::conflict(
                "Stop active responses before updating these conversations",
            ));
        }
        if action == "delete" {
            // One at a time as Delete does, so a temporary chat takes its pasted text.
            for id in ids {
                delete_in(&mut tx, owner, *id).await?;
            }
        } else {
            sqlx::query("UPDATE conversations SET archived=$3,updated_at=clock_timestamp() WHERE owner_id=$1 AND id=ANY($2)").bind(owner).bind(ids).bind(action=="archive").execute(&mut *tx).await?;
            if action == "unarchive" {
                seen_by_restoring(&mut tx, owner, ids).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn export(&self, owner: Uuid, ids: &[Uuid]) -> Result<ChatArchive, ApiError> {
        validate_ids(ids)?;
        // Under the owner's lock: the chats and which files go with them, read for
        // all of them at once so the lock is held for the same few statements
        // however many chats there are. The files' bytes are read after the
        // commit, as for a turn, since only the archive's own size check needs them.
        let mut tx = self.owner_transaction(owner).await?;
        let rows: Vec<(Uuid, String, String, String, Value, bool)> = sqlx::query_as(
            "SELECT id,title,model,reasoning_effort,settings,temporary FROM conversations WHERE owner_id=$1 AND id=ANY($2)",
        )
        .bind(owner)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        let mut paths = read_paths(&mut tx, owner, ids).await?;
        let mut chats = Vec::new();
        for id in ids {
            let (_, title, model, reasoning_effort, settings, temporary) = rows
                .iter()
                .find(|row| row.0 == *id)
                .cloned()
                .ok_or_else(ApiError::not_found)?;
            if temporary {
                return Err(ApiError::bad("A temporary chat can't be exported"));
            }
            let messages = paths.remove(id).unwrap_or_default();
            if messages.iter().any(|m| m.status == "pending") {
                return Err(ApiError::conflict("Stop responses before exporting"));
            }
            chats.push((title, model, reasoning_effort, settings, messages));
        }
        let messages = chats
            .iter()
            .map(|chat| chat.4.iter().map(|m| m.id).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let archives =
            attachments::load_for_archives(&mut tx, owner, &messages, ARCHIVE_BYTES).await?;
        let chats = chats.into_iter().zip(archives).collect::<Vec<_>>();
        tx.commit().await?;

        let mut conversations = Vec::new();
        let mut omitted = Vec::new();
        let mut bytes = 0usize;
        for (
            (title, model, reasoning_effort, settings, messages),
            attachments::ForArchive {
                files,
                mut left_out,
            },
        ) in chats
        {
            let mut files = attachments::read_messages(&self.files, files).await?;
            let exported = ArchivedChat {
                title,
                model,
                reasoning_effort: serde_json::from_value(json!(reasoning_effort))
                    .map_err(|_| ApiError::internal())?,
                settings: serde_json::from_value(settings).map_err(|_| ApiError::internal())?,
                messages: messages
                    .into_iter()
                    .map(|m| {
                        let mut content = m.content;
                        // A file too large for the export is named where it was.
                        for file in left_out.remove(&m.id).unwrap_or_default() {
                            content.push_str(&format!(
                                "\n\n[Attached file \"{}\" was left out of this export: it is too large to include.]",
                                file.name
                            ));
                            omitted.push(file.name);
                        }
                        ArchivedMessage {
                            attachments: files
                                .remove(&m.id)
                                .unwrap_or_default()
                                .iter()
                                .map(Attachment::archive)
                                .collect(),
                            role: m.role,
                            content,
                            reasoning_content: m.reasoning_content,
                            status: m.status,
                            settings: m.settings,
                            usage: m.usage,
                            finish_reason: m.finish_reason,
                            error_message: m.error_message,
                        }
                    })
                    .collect(),
            };
            bytes += serde_json::to_vec(&exported)
                .map_err(|_| ApiError::internal())?
                .len();
            if bytes > ARCHIVE_BYTES - 1024 {
                return Err(ApiError::bad(
                    "This export exceeds 10 MiB. Select fewer conversations.",
                ));
            }
            conversations.push(exported);
        }
        Ok(ChatArchive {
            format: "obleth-chat".into(),
            version: 1,
            conversations,
            left_out: omitted,
        })
    }
    pub async fn import(
        &self,
        owner: Uuid,
        mut archive: ChatArchive,
    ) -> Result<Vec<ConversationSummary>, ApiError> {
        if archive.format != "obleth-chat"
            || archive.version != 1
            || archive.conversations.is_empty()
            || archive.conversations.len() > MAX_ARCHIVE_CONVERSATIONS
        {
            return Err(ApiError::bad(
                "Choose an Obleth Chat v1 export containing 1–50 conversations",
            ));
        }
        if serde_json::to_vec(&archive)
            .map_err(|_| ApiError::bad("Invalid archive"))?
            .len()
            > ARCHIVE_BYTES
        {
            return Err(ApiError::bad("Import exceeds 10 MiB"));
        }
        for chat in &mut archive.conversations {
            validate_title(&chat.title)?;
            validate_model(&chat.model)?;
            chat.settings.validate()?;
            if chat.messages.len() > MAX_HISTORY {
                return Err(ApiError::bad(
                    "An imported conversation exceeds 200 messages",
                ));
            }
            let mut bytes = 0;
            for m in &mut chat.messages {
                if !matches!(m.role.as_str(), "user" | "assistant")
                    || !matches!(m.status.as_str(), "completed" | "error" | "interrupted")
                    || (m.role == "user"
                        && (m.status != "completed" || !m.reasoning_content.is_empty()))
                    || m.content.contains('\0')
                    || m.reasoning_content.contains('\0')
                {
                    return Err(ApiError::bad("Invalid imported message"));
                }
                // Regenerating reuses stored prompts, which must meet the send limit.
                if m.role == "user" && m.content.chars().count() > MAX_USER_MESSAGE_CHARS {
                    return Err(ApiError::bad(
                        "An imported user message exceeds 12,000 characters",
                    ));
                }
                if m.attachments.len() > attachments::MAX_PER_MESSAGE
                    || (m.role != "user" && !m.attachments.is_empty())
                {
                    return Err(ApiError::bad(
                        "Only user messages can contain up to four attachments",
                    ));
                }
                let size = m.content.len() + m.reasoning_content.len();
                bytes += size;
                if size > MAX_RESPONSE_BYTES || bytes > MAX_CONVERSATION_BYTES {
                    return Err(ApiError::bad("Imported messages exceed the storage limit"));
                }
                if m.error_message
                    .as_ref()
                    .is_some_and(|v| v.chars().count() > 1000)
                    || m.finish_reason.as_ref().is_some_and(|v| v.len() > 80)
                {
                    return Err(ApiError::bad("Invalid imported message result"));
                }
                if let Some(v) = &mut m.settings {
                    // A reply's record is its model and parameters, which are checked.
                    // An export also carries what Chat noted about the reply (that Auto
                    // chose it, a comparison): that stays behind, as would anything a
                    // later version adds.
                    let bad = || ApiError::bad("Invalid imported generation settings");
                    let map = v.as_object_mut().ok_or_else(bad)?;
                    map.retain(|key, _| {
                        key == "model" || crate::models::PARAMETER_KEYS.contains(&key.as_str())
                    });
                    // Version selection copies a snapshot model into the conversation.
                    if let Some(model) = map.get("model") {
                        validate_model(model.as_str().ok_or_else(bad)?)?;
                    }
                    let mut parameters = map.clone();
                    parameters.remove("model");
                    let p: ParameterOverrides =
                        serde_json::from_value(Value::Object(parameters)).map_err(|_| bad())?;
                    p.validate()?;
                }
                if let Some(v) = &mut m.usage {
                    // The counts and timings Chat records, each a whole number.
                    let map = v
                        .as_object_mut()
                        .ok_or_else(|| ApiError::bad("Invalid imported token usage"))?;
                    map.retain(|key, _| {
                        USAGE_COUNTS.contains(&key.as_str())
                            || USAGE_MEASURES.contains(&key.as_str())
                    });
                    let fits = map.iter().all(|(key, n)| {
                        if USAGE_COUNTS.contains(&key.as_str()) {
                            n.as_u64().is_some()
                        } else {
                            n.as_f64()
                                .is_some_and(|n| n.is_finite() && (0.0..1e9).contains(&n))
                        }
                    });
                    if !fits {
                        return Err(ApiError::bad("Invalid imported token usage"));
                    }
                }
            }
        }
        let mut tx = self.owner_transaction(owner).await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
        if count + archive.conversations.len() as i64 > MAX_CONVERSATIONS_PER_USER {
            return Err(ApiError::bad(
                "Import would exceed the 1,000 conversation limit",
            ));
        }
        let ids: Vec<Uuid> = archive
            .conversations
            .iter()
            .map(|_| Uuid::new_v4())
            .collect();
        sqlx::query("INSERT INTO conversations(id,owner_id,title,model,reasoning_effort,settings)
            SELECT u.id,$1,u.title,u.model,u.reasoning_effort,u.settings
            FROM unnest($2::uuid[],$3::text[],$4::text[],$5::text[],$6::jsonb[]) AS u(id,title,model,reasoning_effort,settings)")
            .bind(owner)
            .bind(&ids)
            .bind(archive.conversations.iter().map(|c| c.title.trim()).collect::<Vec<_>>())
            .bind(archive.conversations.iter().map(|c| c.model.as_str()).collect::<Vec<_>>())
            .bind(archive.conversations.iter().map(|c| c.reasoning_effort.as_str()).collect::<Vec<_>>())
            .bind(archive.conversations.iter().map(|c| json!(c.settings)).collect::<Vec<_>>())
            .execute(&mut *tx)
            .await?;
        let mut rows = MessageRows::default();
        let (mut linked, mut files, mut positions) = (vec![], vec![], vec![]);
        let (mut chats, mut leaves) = (vec![], vec![]);
        for (chat, &id) in archive.conversations.into_iter().zip(&ids) {
            let message_ids: Vec<Uuid> = chat.messages.iter().map(|_| Uuid::new_v4()).collect();
            if let Some(&leaf) = message_ids.last() {
                chats.push(id);
                leaves.push(leaf);
            }
            for (ordinal, m) in chat.messages.into_iter().enumerate() {
                let message = message_ids[ordinal];
                let file_ids = attachments::import_in(
                    &mut tx,
                    &self.files,
                    &self.limits,
                    owner,
                    &m.attachments,
                )
                .await?;
                for (position, file) in file_ids.into_iter().enumerate() {
                    linked.push(message);
                    files.push(file);
                    positions.push(position as i16);
                }
                rows.push(NewMessage {
                    id: message,
                    conversation: id,
                    ordinal: ordinal as i32,
                    generation: (m.role == "assistant").then(Uuid::new_v4),
                    role: m.role,
                    content: m.content,
                    reasoning: m.reasoning_content,
                    status: m.status,
                    settings: m.settings,
                    usage: m.usage,
                    finish_reason: m.finish_reason,
                    error: m.error_message,
                    created: None,
                    parent: ordinal.checked_sub(1).map(|p| message_ids[p]),
                    child: message_ids.get(ordinal + 1).copied(),
                });
            }
        }
        rows.insert(&mut tx).await?;
        sqlx::query("INSERT INTO message_attachments(message_id,attachment_id,position) SELECT * FROM unnest($1::uuid[],$2::uuid[],$3::smallint[])")
            .bind(&linked)
            .bind(&files)
            .bind(&positions)
            .execute(&mut *tx)
            .await?;
        set_leaves(&mut tx, owner, &chats, &leaves).await?;
        let imported = sqlx::query_as::<_, ConversationSummary>(sqlx::AssertSqlSafe(format!(
            "SELECT {SUMMARY} FROM conversations WHERE owner_id=$2 AND id=ANY($1) ORDER BY array_position($1,id)"
        )))
        .bind(&ids)
        .bind(owner)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(imported)
    }
}
fn search_error(error: sqlx::Error) -> ApiError {
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("57014") => ApiError::unavailable("Search took too long. Try a more specific search."),
        _ => error.into(),
    }
}
/// Each chat's selected path, as `read_path` reads one, for several chats in one
/// statement; without attachment metadata, versions or ratings, which an
/// archive does not carry.
async fn read_paths(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Message>>, ApiError> {
    let rows = sqlx::query(
        "WITH RECURSIVE path AS (
           SELECT m.*,0 AS depth FROM messages m JOIN conversations c ON c.selected_leaf_id=m.id
             WHERE c.id=ANY($1) AND c.owner_id=$2 AND m.conversation_id=c.id
           UNION ALL SELECT m.*,p.depth+1 FROM messages m JOIN path p ON m.id=p.parent_message_id
             WHERE m.conversation_id=p.conversation_id AND p.depth<200
         ) SELECT conversation_id,id,role,content,reasoning_content,status,usage,request_id,settings,finish_reason,error_message,created_at,parent_message_id,follow_ups,
           follow_ups_status,activity
           FROM path ORDER BY conversation_id,depth DESC",
    )
    .bind(ids)
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    let mut paths: HashMap<Uuid, Vec<Message>> = HashMap::new();
    for row in rows {
        paths
            .entry(row.try_get("conversation_id")?)
            .or_default()
            .push(Message::from_row(&row)?);
    }
    Ok(paths)
}

fn validate_ids(ids: &[Uuid]) -> Result<(), ApiError> {
    if ids.is_empty()
        || ids.len() > MAX_ARCHIVE_CONVERSATIONS
        || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
    {
        return Err(ApiError::bad("Select 1–50 distinct conversations"));
    }
    Ok(())
}

/// A chat a routine's run left that the person restores is theirs now: its run counts
/// as seen, so the chat is not deleted with a quiet run.
async fn seen_by_restoring(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    ids: &[Uuid],
) -> Result<(), ApiError> {
    sqlx::query("UPDATE routine_runs SET seen_at = NOW() WHERE conversation_id = ANY($1) AND owner_id = $2 AND status <> 'running' AND seen_at IS NULL")
        .bind(ids)
        .bind(owner)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Phrased;

    #[test]
    fn quoted_phrases_become_words_of_their_own() {
        let p = Phrased::from("\"solar wind\" plasma -\"magnetic field\"");
        assert_eq!(p.query, " oblethphrase0  plasma -oblethphrase1 ");
        assert_eq!(p.phrases, ["solar wind", "magnetic field"]);
        assert_eq!(p.words, ["oblethphrase0", "oblethphrase1"]);
        assert_eq!(Phrased::from("red -blue").query, "red -blue");
        assert!(Phrased::from("red -blue").phrases.is_empty());
        let open = Phrased::from("x\"solar wind");
        assert_eq!(
            (open.query.as_str(), open.phrases),
            ("x oblethphrase0 ", vec!["solar wind".to_owned()])
        );
        assert!(Phrased::from("\"!!\" plasma").phrases.is_empty());
        let joined = Phrased::from("\"solar wind\" gpt-oss -foo_bar -red -> end-");
        assert_eq!(
            joined.query,
            " oblethphrase0   oblethphrase1 -oblethphrase2 -red -> end-"
        );
        assert_eq!(joined.phrases, ["solar wind", "gpt-oss", "foo_bar"]);
        let taken = Phrased::from("oblethphrase0 \"a b\"");
        assert_eq!(taken.words, ["oblethphrasex0"]);
    }
}
