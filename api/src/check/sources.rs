//! What a chat has to check a statement against, and finding passages in it. Only what
//! Chat already holds for the chat is read: the files attached to its messages, the
//! knowledge collections it searches (its own, its project's, or a notebook chat's
//! ticked sources, which include web pages kept in the project) and its project's
//! research runs. Nothing is fetched from anywhere else.

use super::statement::{self, Kind, Runs, Source};
use crate::knowledge::{Knowledge, VISIBLE};
use crate::{auth::Identity, error::ApiError, files::Files, gateway::Gateway};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

/// Files of a chat read whole, at most.
const MAX_FILES: i64 = 40;
/// Passages asked for from the chat's collections, from its long attachments, and the
/// best parts of files read whole.
const SEARCHED: usize = 6;
const ATTACHED: usize = 3;
const FILE_PARTS: usize = 3;
/// Characters of a file in one part.
const PART_CHARS: usize = 1500;
/// Sources a model reads at most.
const MAX_SOURCES: usize = 10;
/// Passages a quotation is looked for in, besides their neighbours.
const LOOKED_AT: i64 = 20;

/// Everything a chat has to check against.
#[derive(Default)]
pub struct ChatSources {
    /// Text files and documents attached in the chat and read whole.
    pub files: Vec<Source>,
    /// Collections the chat searches.
    pub collections: Vec<Uuid>,
    /// In a notebook chat, the ticked documents among them.
    pub documents: Option<Vec<Uuid>>,
    /// Collections of documents attached in the chat that are too long to read whole.
    pub attached: Vec<Uuid>,
    /// Files attached in the chat that could not be read, by name: not checked, which
    /// is not the same as not containing the words.
    pub unread: Vec<String>,
    pub runs: Option<Runs>,
}

impl ChatSources {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && (self.collections.is_empty()
                || self.documents.as_ref().is_some_and(|d| d.is_empty()))
            && self.attached.is_empty()
            && self.runs.is_none()
    }

    /// The names of what was checked against, for the result: files, then
    /// collections, then the runs.
    pub async fn names(&self, pool: &PgPool) -> Vec<String> {
        let mut names: Vec<String> = self.files.iter().map(|f| f.text.name.clone()).collect();
        let searched = match &self.documents {
            Some(documents) => sqlx::query_scalar(
                "SELECT name FROM knowledge_documents WHERE id = ANY($1) ORDER BY name LIMIT 20",
            )
            .bind(documents)
            .fetch_all(pool)
            .await,
            None => sqlx::query_scalar(
                "SELECT name FROM knowledge_collections WHERE id = ANY($1) ORDER BY name LIMIT 20",
            )
            .bind(&self.collections)
            .fetch_all(pool)
            .await,
        };
        names.extend(searched.unwrap_or_default());
        names.extend(
            sqlx::query_scalar::<_, String>(
                "SELECT name FROM knowledge_collections WHERE id = ANY($1) ORDER BY name LIMIT 20",
            )
            .bind(&self.attached)
            .fetch_all(pool)
            .await
            .unwrap_or_default(),
        );
        if self.runs.is_some() {
            names.push("Research runs".into());
        }
        names.dedup();
        names
    }
}

/// The reply `reply` and the messages before it in chat `chat` (SQL parameters such as
/// "$4"), as an SQL subquery of their ids: the files a reply could have read, and none
/// from versions it did not follow.
fn before_reply(chat: &str, reply: &str) -> String {
    format!(
        "(WITH RECURSIVE path AS (
           SELECT id, parent_message_id, 0 AS depth FROM messages WHERE id = {reply} AND conversation_id = {chat}
           UNION ALL SELECT pm.id, pm.parent_message_id, p.depth + 1 FROM messages pm
             JOIN path p ON pm.id = p.parent_message_id WHERE pm.conversation_id = {chat} AND p.depth < 200
         ) SELECT id FROM path)"
    )
}

/// What `owner`'s chat has for checking `reply`. Collections count only with knowledge
/// search set up.
pub async fn gather(
    pool: &PgPool,
    files: &Files,
    knowledge: bool,
    owner: Uuid,
    conversation: Uuid,
    reply: Uuid,
) -> Result<ChatSources, ApiError> {
    let mut sources = ChatSources::default();
    type Row = (
        Uuid,
        String,
        String,
        Option<Vec<u8>>,
        Option<String>,
        Option<String>,
        bool,
    );
    // A document's original bytes are never read: its text was kept when it was uploaded.
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT ON (a.id) a.id, a.name, a.kind, CASE WHEN a.kind = 'text' THEN a.data END,
                CASE WHEN a.kind = 'text' THEN a.object_key END, a.extracted_text, a.searched
         FROM message_attachments ma JOIN attachments a ON a.id = ma.attachment_id
         JOIN messages m ON m.id = ma.message_id
         WHERE m.conversation_id = $1 AND a.owner_id = $2 AND a.kind IN ('text', 'document')
           AND m.id IN {}
         ORDER BY a.id LIMIT $3",
        before_reply("$1", "$4")
    )))
    .bind(conversation)
    .bind(owner)
    .bind(MAX_FILES)
    .bind(reply)
    .fetch_all(pool)
    .await?;
    for (id, name, kind, data, key, text, searched) in rows {
        let passages = match (kind.as_str(), text) {
            ("text", _) => match files
                .read(data, key, crate::attachments::MAX_TEXT_BYTES)
                .await
            {
                Ok(bytes) => vec![(None, None, String::from_utf8_lossy(&bytes).into_owned())],
                Err(_) => {
                    tracing::warn!(file = %id, "a source check could not read an attached file");
                    sources.unread.push(name);
                    continue;
                }
            },
            ("document", Some(text)) if !searched => marked_passages(&text),
            _ => continue,
        };
        if passages.iter().any(|p| !p.2.trim().is_empty()) {
            sources
                .files
                .push(Source::new(Kind::Attachment, id, &name, passages));
        }
    }
    if knowledge {
        sources.attached = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM knowledge_collections WHERE owner_id = $2 AND conversation_id = $1 AND attachment_id IN (
               SELECT ma.attachment_id FROM message_attachments ma WHERE ma.message_id IN {}) ORDER BY id",
            before_reply("$1", "$3")
        )))
        .bind(conversation)
        .bind(owner)
        .bind(reply)
        .fetch_all(pool)
        .await?;
        // A notebook chat keeps to the ticked sources, as its replies do.
        match crate::notebook::restriction(pool, owner, conversation).await? {
            Some(restriction) => {
                sources.collections = restriction.collections;
                sources.documents = Some(restriction.documents);
            }
            None => {
                let mut ids = crate::knowledge::for_conversation(pool, owner, conversation).await?;
                if let Some(project) =
                    crate::projects::for_conversation(pool, owner, conversation).await
                {
                    for id in project.collections {
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                }
                sources.collections = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT c.id FROM knowledge_collections c WHERE c.id = ANY($2) AND {VISIBLE} ORDER BY c.name, c.id"
                )))
                .bind(owner)
                .bind(&ids)
                .fetch_all(pool)
                .await?;
            }
        }
    }
    if let Some(project) = crate::projects::for_conversation(pool, owner, conversation).await {
        if let Some(crate::research::tools::Standing::Here(research)) =
            crate::research::tools::standing(pool, owner, conversation, project.id).await
        {
            if let Some((facts, metric, keys)) =
                crate::research::report::facts(pool, &research).await
            {
                if !facts.is_empty() {
                    sources.runs = Some(Runs {
                        research: research.id,
                        facts,
                        metric,
                        keys,
                    });
                }
            }
        }
    }
    Ok(sources)
}

/// A document's kept text as passages, by the "[Page 3]" and "[Page 3 · Results]"
/// lines that start its pages and sections (knowledge::extract::marked_text).
pub fn marked_passages(text: &str) -> Vec<(Option<i32>, Option<String>, String)> {
    let mut out = vec![];
    let mut at: (Option<i32>, Option<String>) = (None, None);
    for block in text.split("\n\n") {
        let mut body = block;
        if let Some((first, rest)) = block
            .split_once('\n')
            .or(Some((block, "")))
            .filter(|(first, _)| first.starts_with('[') && first.ends_with(']'))
        {
            let inner = &first[1..first.len() - 1];
            let (head, section) = match inner.split_once(" · ") {
                Some((head, section)) => (head, Some(section.to_owned())),
                None => (inner, None),
            };
            at = match head
                .strip_prefix("Page ")
                .and_then(|n| n.trim().parse::<i32>().ok())
            {
                Some(page) => (Some(page), section),
                None => (None, Some(inner.to_owned())),
            };
            body = rest;
        }
        if !body.trim().is_empty() {
            out.push((at.0, at.1.clone(), body.to_owned()));
        }
    }
    out
}

impl ChatSources {
    /// Where a quotation is in the chat's sources, word for word: in a file read whole,
    /// or in a document whose passages hold its words. None when it is in none.
    pub async fn look_up(
        &self,
        pool: &PgPool,
        owner: Uuid,
        quotation: &str,
    ) -> Result<Option<Value>, ApiError> {
        for file in &self.files {
            if let Some(found) = statement::find(file, quotation) {
                return Ok(Some(found));
            }
        }
        let longest = quotation
            .split('…')
            .flat_map(|p| p.split("..."))
            .max_by_key(|p| p.len())
            .unwrap_or(quotation)
            .trim();
        for (collections, documents) in [
            (&self.collections, self.documents.as_deref()),
            (&self.attached, None),
        ] {
            if collections.is_empty() || documents.is_some_and(|d| d.is_empty()) {
                continue;
            }
            for source in candidates(pool, owner, collections, documents, longest).await? {
                if let Some(found) = statement::find(&source, quotation) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }

    /// The passages most relevant to the statement, each a source of its own so a
    /// quotation is looked up only in the passage the model names. The error is a
    /// sentence for the person.
    pub async fn passages(
        &self,
        knowledge: Option<&Knowledge>,
        gateway: Option<&Gateway>,
        owner: &Identity,
        statement: &str,
    ) -> Result<Vec<Source>, String> {
        let mut found: Vec<Source> = vec![];
        if let (Some(knowledge), Some(gateway)) = (knowledge, gateway) {
            for (collections, documents, limit) in [
                (&self.collections, self.documents.as_deref(), SEARCHED),
                (&self.attached, None, ATTACHED),
            ] {
                if collections.is_empty() || documents.is_some_and(|d| d.is_empty()) {
                    continue;
                }
                let hits = knowledge
                    .search_in(gateway, owner, collections, documents, statement, limit)
                    .await
                    .map_err(|e| format!("Chat could not search this chat's sources: {}", e.1))?;
                for hit in hits {
                    found.push(Source::new(
                        Kind::Document,
                        hit.document,
                        &hit.name,
                        vec![(hit.page, hit.section, hit.content)],
                    ));
                }
            }
        }
        found.extend(best_parts(&self.files, statement));
        if let Some(runs) = &self.runs {
            if names_a_run(statement) {
                found.push(runs.source());
            }
        }
        let mut kept: Vec<Source> = vec![];
        for source in found {
            let same = kept.iter().any(|k| {
                k.text.document == source.text.document && k.text.passages == source.text.passages
            });
            if !same && kept.len() < MAX_SOURCES {
                kept.push(source);
            }
        }
        Ok(kept)
    }
}

/// Passages of the collections (and only `documents`, when given) whose words include
/// the phrase, with the passage either side, as one source per stretch of a document.
async fn candidates(
    pool: &PgPool,
    owner: Uuid,
    collections: &[Uuid],
    documents: Option<&[Uuid]>,
    phrase: &str,
) -> Result<Vec<Source>, sqlx::Error> {
    // Document, its name, and each passage's place in it, page, section and text.
    type Row = (Uuid, String, i32, Option<i32>, Option<String>, String);
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH hit AS (
            SELECT p.document_id, p.ordinal FROM knowledge_passages p JOIN knowledge_collections c ON c.id = p.collection_id
            WHERE p.collection_id = ANY($2) AND {VISIBLE} AND ($3::uuid[] IS NULL OR p.document_id = ANY($3))
              AND p.tsv @@ phraseto_tsquery('english', $4)
            LIMIT $5)
         SELECT DISTINCT p.document_id, d.name, p.ordinal, p.page, p.section, p.content
         FROM knowledge_passages p JOIN hit h ON h.document_id = p.document_id AND p.ordinal BETWEEN h.ordinal - 1 AND h.ordinal + 1
         JOIN knowledge_documents d ON d.id = p.document_id
         ORDER BY p.document_id, p.ordinal"
    )))
    .bind(owner)
    .bind(collections)
    .bind(documents)
    .bind(phrase)
    .bind(LOOKED_AT)
    .fetch_all(pool)
    .await?;
    let mut out: Vec<Source> = vec![];
    let mut last: Option<(Uuid, i32)> = None;
    for (document, name, ordinal, page, section, content) in rows {
        let follows = last == Some((document, ordinal - 1));
        match out.last_mut() {
            Some(source) if follows => source.text.passages.push((page, section, content)),
            _ => out.push(Source::new(
                Kind::Document,
                document,
                &name,
                vec![(page, section, content)],
            )),
        }
        last = Some((document, ordinal));
    }
    Ok(out)
}

/// Words that say something: lower case, three letters or more, without the commonest.
fn words(text: &str) -> Vec<String> {
    const COMMON: [&str; 24] = [
        "the", "and", "for", "are", "was", "were", "with", "that", "this", "from", "has", "have",
        "had", "not", "but", "its", "his", "her", "their", "they", "which", "into", "than", "then",
    ];
    let mut out: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|w| !COMMON.contains(&w.as_str()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The parts of files read whole that share the most words with the statement.
fn best_parts(files: &[Source], statement: &str) -> Vec<Source> {
    let wanted = words(statement);
    if wanted.is_empty() {
        return vec![];
    }
    let mut scored: Vec<(usize, Source)> = vec![];
    for file in files {
        for (page, section, text) in &file.text.passages {
            let mut part = String::new();
            let mut flush = |part: &mut String| {
                if part.trim().is_empty() {
                    return;
                }
                let have = words(part);
                let score = wanted
                    .iter()
                    .filter(|w| have.binary_search(w).is_ok())
                    .count();
                // Half the statement's words, or two, whichever is fewer.
                if score >= wanted.len().div_ceil(2).min(2) {
                    scored.push((
                        score,
                        Source::new(
                            Kind::Attachment,
                            file.text.document,
                            &file.text.name,
                            vec![(*page, section.clone(), std::mem::take(part))],
                        ),
                    ));
                }
                part.clear();
            };
            for paragraph in text.split("\n\n") {
                if !part.is_empty() && part.len() + paragraph.len() > PART_CHARS {
                    flush(&mut part);
                }
                if !part.is_empty() {
                    part.push_str("\n\n");
                }
                // A paragraph longer than a part is cut at a character boundary.
                let mut rest = paragraph;
                while rest.len() > PART_CHARS {
                    let mut cut = PART_CHARS;
                    while !rest.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    part.push_str(&rest[..cut]);
                    flush(&mut part);
                    rest = &rest[cut..];
                }
                part.push_str(rest);
            }
            flush(&mut part);
        }
    }
    // Best first; among equals, in the order they come.
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored
        .into_iter()
        .take(FILE_PARTS)
        .map(|(_, s)| s)
        .collect()
}

/// Whether a statement talks about runs, so the runs are worth reading.
fn names_a_run(statement: &str) -> bool {
    statement
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case("run") || w.eq_ignore_ascii_case("runs"))
}

/// A little of the reply around the statement, for the model: up to `around`
/// characters each side, found by the statement's letters and digits so that the
/// Markdown around and inside it does not matter. Empty when it cannot be found.
pub fn context(reply: &str, statement: &str, around: usize) -> String {
    // Link targets are not drawn, so they are not part of what was selected.
    let mut shown = String::with_capacity(reply.len());
    let mut rest = reply;
    while let Some(at) = rest.find("](") {
        let (before, after) = rest.split_at(at + 1);
        shown.push_str(before);
        match after.find(')') {
            Some(close) => {
                shown.extend(std::iter::repeat_n(' ', after[..=close].len()));
                rest = &after[close + 1..];
            }
            None => {
                rest = after;
                break;
            }
        }
    }
    shown.push_str(rest);
    let reduce = |text: &str| -> (String, Vec<usize>) {
        let mut out = String::new();
        let mut from = vec![];
        for (at, c) in text.char_indices() {
            if c.is_alphanumeric() {
                for lower in c.to_lowercase() {
                    out.push(lower);
                    from.extend(std::iter::repeat_n(at, lower.len_utf8()));
                }
            }
        }
        (out, from)
    };
    let (reply_reduced, from) = reduce(&shown);
    let (wanted, _) = reduce(statement);
    if wanted.is_empty() {
        return String::new();
    }
    let Some(start) = reply_reduced.find(&wanted) else {
        return String::new();
    };
    let first = from[start];
    let last = from[start + wanted.len() - 1];
    let end = last + reply[last..].chars().next().map_or(0, char::len_utf8);
    let begin = reply[..first]
        .char_indices()
        .rev()
        .nth(around)
        .map_or(0, |(i, _)| i);
    let finish = reply[end..]
        .char_indices()
        .nth(around)
        .map_or(reply.len(), |(i, _)| end + i);
    format!(
        "{}{}{}",
        if begin > 0 { "…" } else { "" },
        &reply[begin..finish],
        if finish < reply.len() { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_documents_kept_text_reads_back_as_passages_by_page() {
        let text = "[Page 1]\nTitle page\n\n[Page 1 · 1 Intro]\nWhy.\n\nMore why.\n\n[Page 2 · 1 Intro]\nMore.\n\n[Sheet: Budget]\nRow";
        assert_eq!(
            marked_passages(text),
            vec![
                (Some(1), None, "Title page".to_owned()),
                (Some(1), Some("1 Intro".to_owned()), "Why.".to_owned()),
                (Some(1), Some("1 Intro".to_owned()), "More why.".to_owned()),
                (Some(2), Some("1 Intro".to_owned()), "More.".to_owned()),
                (None, Some("Sheet: Budget".to_owned()), "Row".to_owned()),
            ]
        );
        assert_eq!(
            marked_passages("No markers.\n\nTwo blocks."),
            vec![
                (None, None, "No markers.".to_owned()),
                (None, None, "Two blocks.".to_owned())
            ]
        );
    }

    #[test]
    fn the_parts_of_a_file_that_share_the_statements_words_are_read() {
        let file = Source::new(
            Kind::Attachment,
            Uuid::nil(),
            "notes.md",
            vec![(
                None,
                None,
                "Cooking notes about bread.\n\nThroughput levels off past 320 concurrent sequences.\n\nGardening.".into(),
            )],
        );
        let parts = best_parts(&[file], "Throughput stops growing past 320 sequences");
        assert_eq!(parts.len(), 1);
        assert!(parts[0].text.passages[0].2.contains("320 concurrent"));
        assert!(best_parts(&[], "anything").is_empty());
    }

    #[test]
    fn the_reply_around_a_statement_is_found_through_its_markdown() {
        let reply = "Intro line.\n\nThe **knee** is at [320 sequences](https://example.org/a) on all models.\n\nOutro.";
        assert_eq!(
            context(reply, "The knee is at 320 sequences on all", 8),
            "…o line.\n\nThe **knee** is at [320 sequences](https://example.org/a) on all models.…"
        );
        assert_eq!(context(reply, "not in the reply", 8), "");
        assert!(names_a_run("Run 4 reached it") && !names_a_run("It is running"));
    }
}
