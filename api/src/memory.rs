//! Memory: what Chat learns about a person across chats. After a reply, a model reads
//! the person's new messages and keeps short statements about them up to date: their
//! role and field, what they work on, the tools they use and how they like answers. Each
//! memory is linked to the topics it is about, which the Memory page draws as a graph.
//!
//! When a person writes, the memories that fit the message (and the ones they pinned)
//! go into the system prompt, and the reply records which ones it was given. People
//! can see, change, pin and delete every memory, add their own, and turn memory off.
//! Temporary chats are never read and never given memories.
//!
//! A memory is general, given to every chat of its owner's, or kept for one project,
//! given only to their chats in that project. A memory is always its owner's alone,
//! even in a project shared with a group. A chat sees, and the pass reading it changes,
//! only the general memories and its own project's.
use crate::audit::{self, Action, Target};
use crate::worker::Start;
use crate::{
    auth::Identity,
    background::{
        identity_of, json_after_thinking, newest_within, settle, think_little, Claims, Failure,
    },
    decisions::{self, Decisions},
    error::ApiError,
    gateway::{model_name, Gateway},
    knowledge::{chat::Question, Knowledge},
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, patch, put},
    Json, Router,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Memories one person may keep.
pub const MAX_MEMORIES: i64 = 500;
pub const KINDS: [&str; 4] = ["about", "work", "preference", "goal"];
pub const TOPIC_KINDS: [&str; 5] = ["project", "tool", "field", "course", "topic"];
const MAX_CONTENT: usize = 500;
const MAX_TOPIC: usize = 60;
/// Memories a chat gets: every pinned one, and the best matches for the message.
const PINNED: i64 = 10;
const RELEVANT: i64 = 8;
/// Cosine distance past which a memory does not fit the message by meaning.
const FIT_DISTANCE: f64 = 0.62;
/// Cosine distance under which a new memory repeats one already kept.
const SAME_DISTANCE: f64 = 0.08;
/// What one pass reads: each message and all of them together cut to these lengths.
const MESSAGE_CHARS: usize = 2_000;
const READ_CHARS: usize = 6_000;
const REPLY_CHARS: usize = 1_200;
/// Memories and topic names a pass shows the model, so it updates rather than repeats.
const KNOWN: i64 = 30;
const KNOWN_TOPICS: i64 = 40;
/// Changes one pass may make.
const MAX_ADDS: usize = 5;
const MAX_CHANGES: usize = 5;
const CLAIM_SECS: f64 = 300.0;
/// How long a chat stays quiet before memory reads its new messages, as insights waits;
/// a message asking to remember or forget something is read right after its reply.
pub const QUIET: Duration = Duration::from_secs(5 * 60);
/// Quiet chats read in one pass of the worker, and at once.
const QUIET_BATCH: i64 = 16;
const QUIET_AT_ONCE: usize = 4;
const MODEL_TIMEOUT: Duration = Duration::from_secs(90);
/// How long finding a chat's memories may hold up the start of a reply.
const RECALL_TIMEOUT: Duration = Duration::from_secs(4);

const LEARN_PROMPT: &str = r#"You keep the memory of a person who uses an AI assistant at a university, so that later chats can be more helpful to them. Read their newest messages and decide what is worth remembering in future chats.

Remember lasting things about the person: their role and field, what they are working on (projects, research, courses, datasets, papers, deadlines), the tools, languages and systems they use, their goals, and how they like answers. Write each memory as one short sentence in the second person, such as "You are a PhD student in hydrology" or "You prefer Python examples with type hints". Be specific: name the project, tool or course.

Never remember: one-off questions or tasks that say nothing lasting about the person; what the assistant said; anything about other people; health, religion, sexuality, politics, ethnicity, immigration status, finances, grades or discipline; anything they call private; passwords, keys, tokens or account numbers. When they ask you to remember something about themselves, remember it. When they ask you to forget something, or a new message shows a memory is out of date, update or forget that memory. Do not repeat a memory that is already known; update it instead when the new message adds to it.

Each memory is about one to three topics: short names (one to four words) of a project, tool, field, course or general topic. Reuse a topic name already in use when one fits.

Reply with JSON only:
{"add": [{"text": "...", "kind": "about|work|preference|goal", "topics": [{"name": "...", "kind": "project|tool|field|course|topic"}]}], "update": [{"id": "m1", "text": "..."}], "forget": ["m2"]}
kind: about = who they are; work = what they work on; preference = how they like answers; goal = what they want to achieve. Use empty lists when nothing changes; most messages change nothing."#;

/// Added to LEARN_PROMPT for a chat in a project, so each new memory says where it goes.
const SCOPE_NOTE: &str = r#"This chat is in the person's project "{project}". Their memories are either general, given to all their chats, or kept for one project, given only to their chats in it; the known memories are their general ones and this project's. For each memory you add, also give "scope": "project" when it is about the work in this project (its data, methods, results, decisions, deadlines, the tools used only for it), or "everywhere" when it is about the person in any chat (who they are, how they like answers, tools they use generally, goals beyond this project). Example: {"text": "...", "kind": "work", "scope": "project", "topics": [...]}"#;

/// The decision each new or changed memory must pass: whether it is a lasting fact about
/// the person or only a detail of the task at hand.
const KEEP_QUESTION: &str = "An assistant proposes remembering this about the person, for all their future chats: \"{memory}\"\nJudging only from the person's messages, is it worth remembering in chats about other things, weeks from now?";
const KEEP_YES: &str = "A lasting fact the messages state about the person: their role or field, an ongoing project, course or deadline, a tool or system they use regularly, a long-term goal, a way they say they always want answers, or something they asked to be remembered";
const KEEP_NO: &str = "Only about the task in this chat (a file name, a setting, a number, a step, a request for one answer, what they are doing right now), or a guess the messages do not state";
const KEEP_TIMEOUT: Duration = Duration::from_secs(30);

const TAG_PROMPT: &str = r#"You file a memory an AI assistant keeps about a person. Reply with JSON only: {"kind": "about|work|preference|goal", "topics": [{"name": "...", "kind": "project|tool|field|course|topic"}]}
kind: about = who they are; work = what they work on; preference = how they like answers; goal = what they want to achieve. topics: one to three short names (one to four words) of the project, tool, field, course or general topic the memory is about. Reuse a topic name already in use when one fits."#;

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Settings {
    pub enabled: bool,
    pub default_on: bool,
    pub model: Option<String>,
}

pub async fn settings(pool: &PgPool) -> Result<Settings, sqlx::Error> {
    sqlx::query_as("SELECT enabled, default_on, model FROM memory_settings WHERE id")
        .fetch_one(pool)
        .await
}

/// Whether people can use memory on this server.
pub async fn available(s: &AppState) -> bool {
    s.gateway.is_some()
        && settings(&s.store.pool)
            .await
            .is_ok_and(|m| m.enabled && m.model.is_some())
}

/// A person's choices: whether chats use memories, and whether chats are read for new ones.
#[derive(Clone, Copy, Debug)]
pub struct Choices {
    pub use_memory: bool,
    pub learn: bool,
}

pub async fn choices(pool: &PgPool, user: Uuid, default_on: bool) -> Result<Choices, sqlx::Error> {
    let row: Option<(bool, bool)> =
        sqlx::query_as("SELECT use_memory, learn FROM memory_choices WHERE user_id = $1")
            .bind(user)
            .fetch_optional(pool)
            .await?;
    Ok(match row {
        Some((use_memory, learn)) => Choices { use_memory, learn },
        None => Choices {
            use_memory: default_on,
            learn: default_on,
        },
    })
}

// ---------------------------------------------------------------------------------
// Recall: the memories a reply is given.

/// The memories found for one reply, and whether Chat learns from the chat.
pub struct Recall {
    items: Vec<(Uuid, String, bool)>,
    learns: bool,
}

/// What a reply is told when Chat reads its chat for memories: a request to remember
/// or forget is acted on right after the reply, without a tool.
const LEARNS_NOTE: &str = "When the person asks you to remember or forget something about themselves, Chat does it on its own within a minute of your reply, and they can check it on their Memory page. Tell them it will be remembered or forgotten; don't save it anywhere else, and don't say you can't.";

impl Recall {
    /// The system prompt section: the memories, and how remembering works.
    pub fn prompt(&self) -> String {
        let mut text = String::from("# Memory");
        if !self.items.is_empty() {
            text.push_str("\nChat keeps these memories from the person's earlier chats, and they can see and change them on their Memory page. Use them when they help, for example to fit an answer to their work, their tools or how they like answers. Don't list them, and don't say \"based on my memory\" or the like; just answer well. If one seems out of date, go by what the person says now.");
            for (_, content, _) in &self.items {
                text.push_str(&format!("\n- {content}"));
            }
        }
        if self.learns {
            text.push('\n');
            text.push_str(LEARNS_NOTE);
        }
        text
    }

    /// Whether the reply was given any memories, so the page shows what they were.
    pub fn recalled(&self) -> bool {
        !self.items.is_empty()
    }
    /// Whether Chat learns from this chat, so a request to remember is Memory's.
    pub fn learns(&self) -> bool {
        self.learns
    }

    /// The activity entry the reply keeps, so the page can show what it was given.
    pub fn entry(&self) -> Value {
        json!({"id":"memory-recalled","kind":"recalled","status":"completed",
            "summary":format!("Remembered {}", count(self.items.len())),
            "items":self.items.iter().map(|(id, content, pinned)| json!({"id":id,"text":content,"pinned":pinned})).collect::<Vec<_>>()})
    }
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 thing".into()
    } else {
        format!("{n} things")
    }
}

/// The memories for a person's message: pinned ones and the best matches, and whether
/// the chat is read for new ones. None when memory is off for them, for this server
/// or for the chat, or nothing fits and the chat is not read.
pub async fn recall(
    s: &AppState,
    gateway: &Gateway,
    user: &Identity,
    conversation: Uuid,
    question: &Question,
) -> Option<Recall> {
    match tokio::time::timeout(
        RECALL_TIMEOUT,
        find(s, gateway, user, conversation, question),
    )
    .await
    {
        Ok(Ok(found)) => found,
        Ok(Err(error)) => {
            tracing::warn!("memory recall failed: {error}");
            None
        }
        Err(_) => {
            tracing::warn!("memory recall timed out");
            None
        }
    }
}

async fn find(
    s: &AppState,
    gateway: &Gateway,
    user: &Identity,
    conversation: Uuid,
    question: &Question,
) -> Result<Option<Recall>, sqlx::Error> {
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    if !settings.enabled {
        return Ok(None);
    }
    let chosen = choices(pool, user.id, settings.default_on).await?;
    let learns = chosen.learn && settings.model.is_some() && s.gateway.is_some();
    if !chosen.use_memory && !learns {
        return Ok(None);
    }
    let Some(Chat {
        temporary: false,
        project,
        ..
    }) = chat_of(pool, user.id, conversation).await?
    else {
        return Ok(None);
    };
    if !chosen.use_memory {
        return Ok(Some(Recall {
            items: Vec::new(),
            learns,
        }));
    }
    let pinned: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, content FROM memories WHERE owner_id = $1 AND pinned
           AND (project_id IS NULL OR project_id = $3)
         ORDER BY updated_at DESC LIMIT $2",
    )
    .bind(user.id)
    .bind(PINNED)
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut items: Vec<(Uuid, String, bool)> =
        pinned.into_iter().map(|(id, c)| (id, c, true)).collect();
    let unpinned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE owner_id = $1 AND NOT pinned
           AND (project_id IS NULL OR project_id = $2))",
    )
    .bind(user.id)
    .bind(project)
    .fetch_one(pool)
    .await?;
    if unpinned && !question.text.is_empty() {
        let vector = match &s.knowledge {
            Some(k) => question.vector(k, gateway, user).await,
            None => None,
        };
        let ranked = rank(
            pool,
            user.id,
            project,
            vector,
            &question.text,
            RELEVANT,
            Some(FIT_DISTANCE),
        )
        .await?;
        if !ranked.is_empty() {
            let rows: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, content FROM memories WHERE id = ANY($1)")
                    .bind(&ranked)
                    .fetch_all(pool)
                    .await?;
            for id in ranked {
                if items.iter().any(|(i, _, _)| *i == id) {
                    continue;
                }
                if let Some((_, content)) = rows.iter().find(|(i, _)| *i == id) {
                    items.push((id, content.clone(), false));
                }
            }
        }
    }
    if items.is_empty() {
        return Ok(learns.then(|| Recall {
            items: Vec::new(),
            learns,
        }));
    }
    let ids: Vec<Uuid> = items.iter().map(|(id, _, _)| *id).collect();
    sqlx::query("UPDATE memories SET uses = uses + 1, used_at = NOW() WHERE id = ANY($1)")
        .bind(&ids)
        .execute(pool)
        .await?;
    Ok(Some(Recall { items, learns }))
}

/// A chat of the person's: whether it is temporary, and the project it is in while they
/// may still use it.
struct Chat {
    temporary: bool,
    project: Option<Uuid>,
    project_name: Option<String>,
}

/// Person `owner`'s chat; None when it is not theirs. A chat in a project they can no
/// longer use is in no project, so it gets only their general memories.
async fn chat_of(
    pool: &PgPool,
    owner: Uuid,
    conversation: Uuid,
) -> Result<Option<Chat>, sqlx::Error> {
    let row: Option<(bool, Option<Uuid>, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT v.temporary, p.id, p.name FROM conversations v
         LEFT JOIN projects p ON p.id = v.project_id AND {}
         WHERE v.id = $2 AND v.owner_id = $1",
            crate::projects::VISIBLE
        )))
        .bind(owner)
        .bind(conversation)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(temporary, project, project_name)| Chat {
        temporary,
        project,
        project_name,
    }))
}

/// The person's unpinned memories that best match `query`, by meaning (`vector`, the
/// query embedded) and by words, best first: their general ones and those of `project`,
/// never another project's. `fit` drops matches by meaning that are further away than it.
async fn rank(
    pool: &PgPool,
    owner: Uuid,
    project: Option<Uuid>,
    vector: Option<&str>,
    query: &str,
    limit: i64,
    fit: Option<f64>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "WITH mine AS (SELECT id, embedding, tsv FROM memories WHERE owner_id = $1 AND NOT pinned
                        AND (project_id IS NULL OR project_id = $6)),
         vec AS (
            SELECT id, ROW_NUMBER() OVER (ORDER BY d) AS r FROM (
                SELECT id, embedding <=> $2::halfvec AS d FROM mine
                WHERE $2::text IS NOT NULL AND embedding IS NOT NULL) v
            WHERE d <= $5 ORDER BY d LIMIT 30
         ), kw AS (
            SELECT id, ROW_NUMBER() OVER (ORDER BY rank DESC) AS r FROM (
                SELECT m.id, ts_rank_cd(m.tsv, q) AS rank FROM mine m, to_tsquery('english', $3) q
                WHERE $3 <> '' AND m.tsv @@ q ORDER BY rank DESC LIMIT 30) k
         )
         SELECT id FROM (SELECT id, r FROM vec UNION ALL SELECT id, r FROM kw) u
         GROUP BY id ORDER BY SUM(1.0 / (60 + r)) DESC LIMIT $4",
    )
    .bind(owner)
    .bind(vector)
    .bind(crate::knowledge::words(query))
    .bind(limit)
    .bind(fit.unwrap_or(2.0))
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Embeds texts as the person, formatted for a halfvec cast; None when the embedding
/// model is not set up or did not answer.
async fn embed(
    k: &Knowledge,
    gateway: &Gateway,
    user: &Identity,
    texts: &[String],
    query: bool,
) -> Option<Vec<String>> {
    let embedding = k.embedding().await.ok()?;
    let input: Vec<String> = texts
        .iter()
        .map(|t| {
            if query {
                embedding.query(t)
            } else {
                embedding.document(t)
            }
        })
        .collect();
    match gateway.embeddings(user, &embedding.model, &input).await {
        Ok(vectors) => Some(
            vectors
                .into_iter()
                .map(crate::knowledge::vector_literal)
                .collect(),
        ),
        Err(error) => {
            tracing::info!("memory embedding deferred: {}", error.1);
            None
        }
    }
}

// ---------------------------------------------------------------------------------
// Learning: reading new messages after a reply.

/// When a reply finishes: when the person asked to remember or forget something, reads
/// the chat's new messages for memories in the background; other chats are read once
/// they have been quiet for QUIET. Returns at once; true when a pass started, so the
/// page looks again for what it learned.
pub async fn after_reply(s: &AppState, user: &Identity, conversation: Uuid, reply: Uuid) -> bool {
    match tokio::time::timeout(Duration::from_secs(2), start(s, user, conversation, reply)).await {
        Ok(Ok(started)) => started,
        Ok(Err(error)) => {
            tracing::warn!(conversation = %conversation, "memory after a reply: {error}");
            false
        }
        Err(_) => false,
    }
}

async fn start(
    s: &AppState,
    user: &Identity,
    conversation: Uuid,
    reply: Uuid,
) -> Result<bool, sqlx::Error> {
    let latest: Option<String> = sqlx::query_scalar(
        "SELECT content FROM messages WHERE conversation_id = $1 AND role = 'user' ORDER BY ordinal DESC LIMIT 1",
    )
    .bind(conversation)
    .fetch_optional(&s.store.pool)
    .await?;
    if !latest.as_deref().is_some_and(asks_to_remember) {
        return Ok(false);
    }
    let Some(pass) = claim(s, user, conversation).await? else {
        return Ok(false);
    };
    tokio::spawn(pass.run(conversation, reply));
    Ok(true)
}

/// Whether the person asked, in so many words, to remember or forget something.
fn asks_to_remember(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric()).any(|word| {
        ["remember", "forget", "memorize", "memorise"]
            .iter()
            .any(|w| word.eq_ignore_ascii_case(w))
    })
}

/// Reads the chats whose new messages have waited `quiet` since the last one, as their
/// owners. Returns how many it read.
pub async fn read_quiet(s: &AppState, quiet: Duration) -> Result<usize, sqlx::Error> {
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    if s.gateway.is_none() || !settings.enabled || settings.model.is_none() {
        return Ok(0);
    }
    // Chats of the last day, so turning memory on does not read everyone's history.
    let due: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT c.id, c.owner_id, reply.id FROM conversations c
         LEFT JOIN memory_reads r ON r.conversation_id = c.id
         CROSS JOIN LATERAL (SELECT m.id FROM messages m WHERE m.conversation_id = c.id AND m.role = 'assistant'
                             ORDER BY m.ordinal DESC LIMIT 1) reply
         WHERE NOT c.temporary AND c.active_generation IS NULL
           AND c.last_message_at < NOW() - make_interval(secs => $1)
           AND c.last_message_at > NOW() - INTERVAL '1 day'
           AND COALESCE((SELECT learn FROM memory_choices WHERE user_id = c.owner_id), $2)
           AND (r.claimed_until IS NULL OR r.claimed_until < NOW())
           AND (r.failed_at IS NULL OR r.failed_at < NOW() - make_interval(mins => 5 * r.attempts))
           AND EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id AND m.role = 'user'
                       AND m.ordinal > COALESCE(r.read_through, -1))
         ORDER BY c.last_message_at LIMIT $3",
    )
    .bind(quiet.as_secs_f64())
    .bind(settings.default_on)
    .bind(QUIET_BATCH)
    .fetch_all(pool)
    .await?;
    let read: Vec<Result<bool, sqlx::Error>> = futures_util::stream::iter(due)
        .map(|(conversation, owner, reply)| async move {
            let Some(user) = identity_of(pool, owner).await? else {
                return Ok(false);
            };
            match claim(s, &user, conversation).await? {
                Some(pass) => {
                    pass.run(conversation, reply).await;
                    Ok(true)
                }
                None => Ok(false),
            }
        })
        .buffer_unordered(QUIET_AT_ONCE)
        .collect()
        .await;
    let mut count = 0;
    for done in read {
        count += usize::from(done?);
    }
    Ok(count)
}

/// Claims a chat for a memory pass as its owner, when memory is on for them and the
/// chat, and the chat has messages from them not yet read. None otherwise.
async fn claim(
    s: &AppState,
    user: &Identity,
    conversation: Uuid,
) -> Result<Option<Claimed>, sqlx::Error> {
    let Some(gateway) = s.gateway.clone() else {
        return Ok(None);
    };
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    let (true, Some(model)) = (settings.enabled, settings.model.clone()) else {
        return Ok(None);
    };
    if !choices(pool, user.id, settings.default_on).await?.learn {
        return Ok(None);
    }
    let Some(Chat {
        temporary: false,
        project,
        project_name,
    }) = chat_of(pool, user.id, conversation).await?
    else {
        return Ok(None);
    };
    // The claim, unless another pass holds it or the last one failed moments ago.
    let read_through: Option<i32> = sqlx::query_scalar(
        "INSERT INTO memory_reads (conversation_id, owner_id, claimed_until)
         VALUES ($1, $2, NOW() + make_interval(secs => $3))
         ON CONFLICT (conversation_id) DO UPDATE SET claimed_until = EXCLUDED.claimed_until
         WHERE (memory_reads.claimed_until IS NULL OR memory_reads.claimed_until < NOW())
           AND (memory_reads.failed_at IS NULL
                OR memory_reads.failed_at < NOW() - make_interval(mins => 5 * memory_reads.attempts))
         RETURNING read_through",
    )
    .bind(conversation)
    .bind(user.id)
    .bind(CLAIM_SECS)
    .fetch_optional(pool)
    .await?;
    let Some(read_through) = read_through else {
        return Ok(None);
    };
    let new: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE conversation_id = $1 AND role = 'user' AND ordinal > $2)",
    )
    .bind(conversation)
    .bind(read_through)
    .fetch_one(pool)
    .await?;
    if !new {
        sqlx::query("UPDATE memory_reads SET claimed_until = NULL WHERE conversation_id = $1")
            .bind(conversation)
            .execute(pool)
            .await?;
        return Ok(None);
    }
    Ok(Some(Claimed {
        pool: pool.clone(),
        knowledge: s.knowledge.clone(),
        decisions: s.decisions.clone(),
        gateway,
        model,
        user: user.clone(),
        project: project.zip(project_name),
        read_through,
    }))
}

/// A chat claimed for a memory pass, with what the pass needs.
struct Claimed {
    pool: PgPool,
    knowledge: Option<Knowledge>,
    decisions: Decisions,
    gateway: Gateway,
    model: String,
    user: Identity,
    project: Option<(Uuid, String)>,
    read_through: i32,
}

impl Claimed {
    /// Reads the chat's new messages and lets go of it; `reply` shows what was learned.
    async fn run(self, conversation: Uuid, reply: Uuid) {
        let pass = Pass {
            pool: &self.pool,
            knowledge: self.knowledge.as_ref(),
            decisions: &self.decisions,
            gateway: &self.gateway,
            model: &self.model,
            user: &self.user,
            project: self.project.as_ref().map(|(id, name)| (*id, name.as_str())),
        };
        let done = pass.learn(conversation, reply, self.read_through).await;
        if let Err(error) = settle(&self.pool, &READS, conversation, done).await {
            tracing::warn!(conversation = %conversation, "memory pass: {error}");
        }
    }
}

/// Memory's claims: a chat whose answer failed is read again 5 minutes later for each
/// failure, up to 100.
const READS: Claims = Claims {
    table: "memory_reads",
    attempts: "LEAST(attempts + 1, 100)",
    failed: "memory could not read a chat",
};

/// One pass over a chat, as its owner. It sees, changes and adds to only what the chat
/// may be given: the person's general memories and those of the chat's project.
struct Pass<'a> {
    pool: &'a PgPool,
    knowledge: Option<&'a Knowledge>,
    decisions: &'a Decisions,
    gateway: &'a Gateway,
    model: &'a str,
    user: &'a Identity,
    /// The chat's project, when it is in one the person may use.
    project: Option<(Uuid, &'a str)>,
}

/// A memory the model may change, under the short id it saw.
struct Known {
    short: String,
    id: Uuid,
    content: String,
    pinned: bool,
}

/// The model's answer, read leniently.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    pub add: Vec<NewMemory>,
    pub update: Vec<(String, String)>,
    pub forget: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Clone)]
pub struct NewMemory {
    pub text: String,
    pub kind: String,
    pub topics: Vec<(String, String)>,
    /// "project" or "everywhere", as the model said for a chat in a project.
    pub scope: Option<String>,
}

/// Whether a memory learned in a chat in a project stays in the project. The model says
/// so for each memory (`scope`); when it does not, the memory's kind decides: what the
/// person works on and wants to achieve stays in the project, who they are and how they
/// like answers goes everywhere.
fn stays_in_project(scope: Option<&str>, kind: &str) -> bool {
    match scope.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("project") => true,
        Some(s) if s.eq_ignore_ascii_case("everywhere") => false,
        _ => matches!(kind, "work" | "goal"),
    }
}

impl Pass<'_> {
    async fn learn(
        &self,
        conversation: Uuid,
        reply: Uuid,
        read_through: i32,
    ) -> Result<(), Failure> {
        let rows: Vec<(i32, String, String)> = sqlx::query_as(
            "SELECT ordinal, role, content FROM messages
             WHERE conversation_id = $1 AND ordinal > $2 AND role IN ('user', 'assistant')
             ORDER BY ordinal",
        )
        .bind(conversation)
        .bind(read_through)
        .fetch_all(self.pool)
        .await?;
        let through = rows.iter().map(|r| r.0).max().unwrap_or(read_through);
        let texts: Vec<String> = rows
            .iter()
            .filter(|r| r.1 == "user")
            .map(|r| r.2.clone())
            .collect();
        let read = newest_within(&texts, MESSAGE_CHARS, READ_CHARS, false);
        let answer: String = rows
            .iter()
            .rev()
            .find(|r| r.1 == "assistant")
            .map(|r| r.2.trim().chars().take(REPLY_CHARS).collect())
            .unwrap_or_default();
        if read.is_empty() {
            self.read_through(conversation, through).await?;
            return Ok(());
        }
        let joined = read.join("\n\n");
        let known = self.known(&joined).await?;
        let topics: Vec<String> = sqlx::query_scalar(
            "SELECT t.name FROM memory_topics t LEFT JOIN memory_links l ON l.topic_id = t.id
             WHERE t.owner_id = $1 GROUP BY t.id ORDER BY COUNT(l.memory_id) DESC, t.name LIMIT $2",
        )
        .bind(self.user.id)
        .bind(KNOWN_TOPICS)
        .fetch_all(self.pool)
        .await?;
        let mut input = String::from("Known memories:\n");
        if known.is_empty() {
            input.push_str("(none yet)\n");
        }
        for k in &known {
            let pin = if k.pinned {
                " (pinned, keep as is)"
            } else {
                ""
            };
            input.push_str(&format!("{}: {}{pin}\n", k.short, k.content));
        }
        input.push_str(&format!(
            "\nTopics in use: {}\n\nThe person's newest messages:\n---\n{}\n---",
            if topics.is_empty() {
                "(none yet)".to_owned()
            } else {
                topics.join(", ")
            },
            read.join("\n---\n")
        ));
        if !answer.is_empty() {
            input.push_str(&format!(
                "\n\nThe assistant's latest reply, for context only (never remember what it says):\n{answer}"
            ));
        }
        let system = match self.project {
            Some((_, name)) => format!(
                "{LEARN_PROMPT}\n\n{}",
                SCOPE_NOTE.replace("{project}", name)
            ),
            None => LEARN_PROMPT.to_owned(),
        };
        let mut body = json!({
            "model": self.model,
            "temperature": 0,
            "stream": false,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": input},
            ],
        });
        think_little(&mut body, None, 1200);
        let response = self
            .gateway
            .complete(self.user, &body, MODEL_TIMEOUT)
            .await
            .map_err(|e| Failure::Answer(e.1))?;
        let changes = changes(&response).ok_or_else(|| {
            Failure::Answer("the model's answer was not the JSON asked for".into())
        })?;
        let changes = self.screen(&read, changes).await?;
        let items = self.apply(conversation, &known, changes).await?;
        if !items.is_empty() {
            let entry = json!({"id":"memory-learned","kind":"learned","status":"completed",
                "summary":format!("Memory updated: {}", count(items.len())),"items":items});
            // A reply whose activity is full keeps its steps and goes without the note.
            sqlx::query(
                "UPDATE messages SET activity = activity || jsonb_build_array($2::jsonb)
                 WHERE id = $1 AND conversation_id = $3 AND jsonb_array_length(activity) < $4",
            )
            .bind(reply)
            .bind(entry)
            .bind(conversation)
            .bind(crate::store::ACTIVITY_MAX as i32)
            .execute(self.pool)
            .await?;
        }
        self.read_through(conversation, through).await?;
        Ok(())
    }

    /// Keeps only the new and changed memories a decision says are worth keeping: a
    /// lasting fact the person's messages state, not a detail of the task at hand. Every
    /// change passes when decisions, or this check, are off. A question left unanswered
    /// drops its change; no answer at all leaves the chat to be read again later.
    async fn screen(&self, read: &[String], mut changes: Changes) -> Result<Changes, Failure> {
        let settings = self.decisions.settings().await?;
        if !settings.on() || !settings.check_memories {
            return Ok(changes);
        }
        // Past these, `apply` takes nothing more.
        changes.add.truncate(MAX_ADDS * 2);
        changes.update.truncate(MAX_CHANGES);
        let texts: Vec<&str> = changes
            .add
            .iter()
            .map(|a| a.text.as_str())
            .chain(changes.update.iter().map(|u| u.1.as_str()))
            .collect();
        if texts.is_empty() {
            return Ok(changes);
        }
        let questions: serde_json::Map<String, Value> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let text: String = text.chars().take(MAX_CONTENT).collect();
                (
                    format!("keep_{i}"),
                    json!({"type": "boolean",
                        "instructions": KEEP_QUESTION.replace("{memory}", &text),
                        "criteria": {"true": KEEP_YES, "false": KEEP_NO}}),
                )
            })
            .collect();
        let response = self
            .decisions
            .ask(
                &settings,
                Some(self.gateway),
                self.user,
                json!({"the person's messages": read.join("\n---\n")}),
                Value::Object(questions),
                KEEP_TIMEOUT,
            )
            .await
            .map_err(|why| Failure::Answer(format!("no decision on what to keep: {why}")))?;
        let keep: Vec<bool> = (0..texts.len())
            .map(|i| decisions::yes_no(&response, &format!("keep_{i}")).is_ok_and(|v| v.yes > 0.5))
            .collect();
        let (adds, updates) = keep.split_at(changes.add.len());
        let mut adds = adds.iter();
        changes.add.retain(|_| *adds.next().unwrap_or(&false));
        let mut updates = updates.iter();
        changes.update.retain(|_| *updates.next().unwrap_or(&false));
        Ok(changes)
    }

    async fn read_through(&self, conversation: Uuid, through: i32) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE memory_reads SET read_through = GREATEST(read_through, $2), claimed_until = NULL,
               attempts = 0, failed_at = NULL WHERE conversation_id = $1",
        )
        .bind(conversation)
        .bind(through)
        .execute(self.pool)
        .await
        .map(|_| ())
    }

    /// The chat's project, when it is in one.
    fn project_id(&self) -> Option<Uuid> {
        self.project.map(|(id, _)| id)
    }

    /// The memories the model sees, of those the chat may be given: all of them for a
    /// person with few, otherwise the pinned ones and the best matches for the new
    /// messages, under short ids.
    async fn known(&self, text: &str) -> Result<Vec<Known>, sqlx::Error> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM memories WHERE owner_id = $1 AND (project_id IS NULL OR project_id = $2)",
        )
        .bind(self.user.id)
        .bind(self.project_id())
        .fetch_one(self.pool)
        .await?;
        let rows: Vec<(Uuid, String, bool)> = if total <= KNOWN {
            sqlx::query_as(
                "SELECT id, content, pinned FROM memories WHERE owner_id = $1
                   AND (project_id IS NULL OR project_id = $2) ORDER BY created_at",
            )
            .bind(self.user.id)
            .bind(self.project_id())
            .fetch_all(self.pool)
            .await?
        } else {
            let vector = match self.knowledge {
                Some(k) => embed(k, self.gateway, self.user, &[text.to_owned()], true)
                    .await
                    .and_then(|mut v| v.pop()),
                None => None,
            };
            let mut ids = rank(
                self.pool,
                self.user.id,
                self.project_id(),
                vector.as_deref(),
                text,
                KNOWN,
                None,
            )
            .await?;
            let pinned: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM memories WHERE owner_id = $1 AND pinned
                   AND (project_id IS NULL OR project_id = $3)
                 ORDER BY updated_at DESC LIMIT $2",
            )
            .bind(self.user.id)
            .bind(PINNED)
            .bind(self.project_id())
            .fetch_all(self.pool)
            .await?;
            ids.extend(pinned);
            if ids.len() < KNOWN as usize {
                let recent: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM memories WHERE owner_id = $1 AND NOT (id = ANY($2))
                       AND (project_id IS NULL OR project_id = $4)
                     ORDER BY COALESCE(used_at, created_at) DESC LIMIT $3",
                )
                .bind(self.user.id)
                .bind(&ids)
                .bind(KNOWN - ids.len() as i64)
                .bind(self.project_id())
                .fetch_all(self.pool)
                .await?;
                ids.extend(recent);
            }
            sqlx::query_as(
                "SELECT id, content, pinned FROM memories WHERE id = ANY($1) ORDER BY created_at",
            )
            .bind(&ids)
            .fetch_all(self.pool)
            .await?
        };
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(i, (id, content, pinned))| Known {
                short: format!("m{}", i + 1),
                id,
                content,
                pinned,
            })
            .collect())
    }

    /// Applies the model's changes; returns what changed, for the reply's card.
    async fn apply(
        &self,
        conversation: Uuid,
        known: &[Known],
        changes: Changes,
    ) -> Result<Vec<Value>, sqlx::Error> {
        let find = |short: &str| known.iter().find(|k| k.short == short.trim() && !k.pinned);
        let mut items = vec![];
        let mut forgotten = vec![];
        for short in changes.forget.iter().take(MAX_CHANGES) {
            if let Some(k) = find(short) {
                let gone = sqlx::query(
                    "DELETE FROM memories WHERE id = $1 AND owner_id = $2 AND NOT pinned
                       AND (project_id IS NULL OR project_id = $3)",
                )
                .bind(k.id)
                .bind(self.user.id)
                .bind(self.project_id())
                .execute(self.pool)
                .await?;
                if gone.rows_affected() > 0 {
                    forgotten.push(k.id);
                    items.push(json!({"id":k.id,"text":k.content,"change":"forgot"}));
                }
            }
        }
        let mut updates = vec![];
        for (short, text) in changes.update.iter().take(MAX_CHANGES) {
            let Some(text) = clean(text) else { continue };
            if let Some(k) = find(short) {
                if forgotten.contains(&k.id) || same(&k.content, &text) {
                    continue;
                }
                updates.push((k.id, text));
            }
        }
        let vectors = match self.knowledge {
            Some(k) => {
                let texts: Vec<String> = updates.iter().map(|u| u.1.clone()).collect();
                if texts.is_empty() {
                    None
                } else {
                    embed(k, self.gateway, self.user, &texts, false).await
                }
            }
            None => None,
        };
        for (i, (id, text)) in updates.iter().enumerate() {
            let vector = vectors.as_ref().and_then(|v| v.get(i).cloned());
            let done = sqlx::query(
                "UPDATE memories SET content = $3, embedding = $4::halfvec, embedding_attempts = 0, updated_at = NOW()
                 WHERE id = $1 AND owner_id = $2 AND NOT pinned AND (project_id IS NULL OR project_id = $5)",
            )
            .bind(id)
            .bind(self.user.id)
            .bind(text)
            .bind(vector)
            .bind(self.project_id())
            .execute(self.pool)
            .await?;
            if done.rows_affected() > 0 {
                items.push(json!({"id":id,"text":text,"change":"updated"}));
            }
        }
        let mut adds: Vec<NewMemory> = vec![];
        for add in changes.add.into_iter() {
            let Some(text) = clean(&add.text) else {
                continue;
            };
            if adds.len() >= MAX_ADDS
                || known.iter().any(|k| same(&k.content, &text))
                || adds.iter().any(|a| same(&a.text, &text))
            {
                continue;
            }
            adds.push(NewMemory { text, ..add });
        }
        if adds.is_empty() {
            self.prune_topics().await?;
            return Ok(items);
        }
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE owner_id = $1")
            .bind(self.user.id)
            .fetch_one(self.pool)
            .await?;
        let room = (MAX_MEMORIES - total).max(0) as usize;
        adds.truncate(room);
        let vectors = match self.knowledge {
            Some(k) if !adds.is_empty() => {
                let texts: Vec<String> = adds.iter().map(|a| a.text.clone()).collect();
                embed(k, self.gateway, self.user, &texts, false).await
            }
            _ => None,
        };
        let source_message: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM messages WHERE conversation_id = $1 AND role = 'user' ORDER BY ordinal DESC LIMIT 1",
        )
        .bind(conversation)
        .fetch_optional(self.pool)
        .await?;
        for (i, add) in adds.iter().enumerate() {
            let vector = vectors.as_ref().and_then(|v| v.get(i).cloned());
            // A memory that says the same as one the chat may be given, by meaning.
            if let Some(vector) = &vector {
                let repeat: Option<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM memories WHERE owner_id = $1 AND embedding IS NOT NULL
                     AND (project_id IS NULL OR project_id = $4)
                     AND embedding <=> $2::halfvec < $3 LIMIT 1",
                )
                .bind(self.user.id)
                .bind(vector)
                .bind(SAME_DISTANCE)
                .bind(self.project_id())
                .fetch_optional(self.pool)
                .await?;
                if repeat.is_some() {
                    continue;
                }
            }
            let id = Uuid::new_v4();
            let kind = if KINDS.contains(&add.kind.as_str()) {
                add.kind.as_str()
            } else {
                "about"
            };
            // In a chat in a project, the memory stays in it or goes everywhere; the
            // reply's card shows which, and lets the person change it.
            let scope = self
                .project_id()
                .filter(|_| stays_in_project(add.scope.as_deref(), kind));
            sqlx::query(
                "INSERT INTO memories (id, owner_id, kind, content, origin, source_conversation_id, source_message_id, embedding, project_id)
                 VALUES ($1, $2, $3, $4, 'learned', $5, $6, $7::halfvec, $8)",
            )
            .bind(id)
            .bind(self.user.id)
            .bind(kind)
            .bind(&add.text)
            .bind(conversation)
            .bind(source_message)
            .bind(vector)
            .bind(scope)
            .execute(self.pool)
            .await?;
            link(self.pool, self.user.id, id, &add.topics).await?;
            items.push(match self.project_id() {
                Some(chat_project) => json!({"id":id,"text":add.text,"change":"added",
                    "projectId":scope,"chatProjectId":chat_project}),
                None => json!({"id":id,"text":add.text,"change":"added"}),
            });
        }
        self.prune_topics().await?;
        Ok(items)
    }

    async fn prune_topics(&self) -> Result<(), sqlx::Error> {
        prune_topics(self.pool, self.user.id).await
    }
}

/// Topics no memory is about any more.
async fn prune_topics(pool: &PgPool, owner: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM memory_topics t WHERE t.owner_id = $1
         AND NOT EXISTS (SELECT 1 FROM memory_links l WHERE l.topic_id = t.id)",
    )
    .bind(owner)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Links a memory to its topics, making the topics the person does not have yet.
async fn link(
    pool: &PgPool,
    owner: Uuid,
    memory: Uuid,
    topics: &[(String, String)],
) -> Result<(), sqlx::Error> {
    // One transaction, so no one sees a new topic before the memory is linked to it.
    let mut tx = pool.begin().await?;
    for (name, kind) in topics.iter().take(3) {
        let Some(name) = topic_name(name) else {
            continue;
        };
        let kind = if TOPIC_KINDS.contains(&kind.as_str()) {
            kind.as_str()
        } else {
            "topic"
        };
        sqlx::query(
            "INSERT INTO memory_topics (id, owner_id, name, kind) VALUES ($1, $2, $3, $4)
             ON CONFLICT (owner_id, lower(name)) DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(owner)
        .bind(&name)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO memory_links (memory_id, topic_id)
             SELECT $1, id FROM memory_topics WHERE owner_id = $2 AND lower(name) = lower($3)
             ON CONFLICT DO NOTHING",
        )
        .bind(memory)
        .bind(owner)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// One line of at most MAX_CONTENT characters, or None when empty.
fn clean(text: &str) -> Option<String> {
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text: String = text.chars().take(MAX_CONTENT).collect();
    (!text.is_empty()).then_some(text)
}

fn topic_name(name: &str) -> Option<String> {
    let name: String = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c == '#' || c == '"' || c == '.')
        .chars()
        .take(MAX_TOPIC)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Whether two memories say the same, ignoring case and punctuation.
fn same(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    norm(a) == norm(b)
}

/// The JSON object in a model's answer, after any thinking.
fn answer_json(response: &Value) -> Option<Value> {
    let text = response["choices"][0]["message"]["content"].as_str()?;
    json_after_thinking(text, '{', '}')
}

fn topics_of(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .map(|topics| {
            topics
                .iter()
                .filter_map(|t| match t {
                    Value::String(name) => Some((name.clone(), "topic".into())),
                    Value::Object(_) => Some((
                        t["name"].as_str()?.to_owned(),
                        t["kind"].as_str().unwrap_or("topic").to_owned(),
                    )),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The changes in a learning answer; None when it holds no JSON object.
pub fn changes(response: &Value) -> Option<Changes> {
    let value = answer_json(response)?;
    let list = |key: &str| value[key].as_array().cloned().unwrap_or_default();
    Some(Changes {
        add: list("add")
            .iter()
            .filter_map(|a| {
                Some(NewMemory {
                    text: a["text"].as_str()?.to_owned(),
                    kind: a["kind"].as_str().unwrap_or("about").to_owned(),
                    topics: topics_of(&a["topics"]),
                    scope: a["scope"].as_str().map(str::to_owned),
                })
            })
            .collect(),
        update: list("update")
            .iter()
            .filter_map(|u| Some((u["id"].as_str()?.to_owned(), u["text"].as_str()?.to_owned())))
            .collect(),
        forget: list("forget")
            .iter()
            .filter_map(|f| match f {
                Value::String(id) => Some(id.clone()),
                Value::Object(_) => f["id"].as_str().map(str::to_owned),
                _ => None,
            })
            .collect(),
    })
}

/// What the model fills in for a memory the person added.
struct Tagging {
    kind: bool,
    topics: bool,
}

/// Files a memory the person added: its kind and topics, from the model.
async fn tag(
    pool: PgPool,
    gateway: Gateway,
    model: String,
    user: Identity,
    memory: Uuid,
    content: String,
    fill: Tagging,
) {
    let topics: Vec<String> = sqlx::query_scalar(
        "SELECT t.name FROM memory_topics t LEFT JOIN memory_links l ON l.topic_id = t.id
         WHERE t.owner_id = $1 GROUP BY t.id ORDER BY COUNT(l.memory_id) DESC, t.name LIMIT $2",
    )
    .bind(user.id)
    .bind(KNOWN_TOPICS)
    .fetch_all(&pool)
    .await
    .unwrap_or_default();
    let mut body = json!({
        "model": model,
        "temperature": 0,
        "stream": false,
        "messages": [
            {"role": "system", "content": TAG_PROMPT},
            {"role": "user", "content": format!("Topics in use: {}\n\nMemory: {content}",
                if topics.is_empty() { "(none yet)".to_owned() } else { topics.join(", ") })},
        ],
    });
    think_little(&mut body, None, 300);
    let Ok(response) = gateway.complete(&user, &body, MODEL_TIMEOUT).await else {
        return;
    };
    let Some(value) = answer_json(&response) else {
        return;
    };
    if fill.kind {
        if let Some(kind) = value["kind"].as_str().filter(|k| KINDS.contains(k)) {
            let _ = sqlx::query("UPDATE memories SET kind = $3 WHERE id = $1 AND owner_id = $2")
                .bind(memory)
                .bind(user.id)
                .bind(kind)
                .execute(&pool)
                .await;
        }
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM memories WHERE id = $1)")
        .bind(memory)
        .fetch_one(&pool)
        .await
        .unwrap_or(false);
    if exists && fill.topics {
        if let Err(error) = link(&pool, user.id, memory, &topics_of(&value["topics"])).await {
            tracing::warn!("memory topics: {error}");
        }
    }
}

// ---------------------------------------------------------------------------------
// The worker: embeddings for memories saved while the embedding model was busy, and
// after the embedding settings change, and chats that went quiet with new messages.

pub async fn worker(s: AppState, shutdown: CancellationToken) {
    crate::worker::every(crate::worker::MEMORY, Start::AfterPeriod, shutdown, || {
        pass(&s, QUIET)
    })
    .await
}

/// One pass of the worker. Embeddings need Knowledge, which needs object storage;
/// reading quiet chats does not, so memory works without a bucket.
pub async fn pass(s: &AppState, quiet: Duration) {
    let Some(gateway) = &s.gateway else {
        return;
    };
    if let Some(knowledge) = &s.knowledge {
        if let Err(error) = embed_missing(&s.store.pool, knowledge, gateway).await {
            tracing::warn!("memory embeddings: {error}");
        }
    }
    if let Err(error) = read_quiet(s, quiet).await {
        tracing::warn!("memory: {error}");
    }
}

/// Embeds memories that have no embedding, a few at a time, as their owners.
pub async fn embed_missing(
    pool: &PgPool,
    knowledge: &Knowledge,
    gateway: &Gateway,
) -> Result<usize, sqlx::Error> {
    // With memory off, nothing reads the embeddings; they are made when it is turned on.
    if !settings(pool).await?.enabled {
        return Ok(0);
    }
    let rows: Vec<(Uuid, Uuid, String, i16)> = sqlx::query_as(
        "UPDATE memories SET embedding_attempts = embedding_attempts + 1 WHERE id IN (
            SELECT id FROM memories WHERE embedding IS NULL AND embedding_attempts < 3
            ORDER BY created_at LIMIT 16 FOR UPDATE SKIP LOCKED)
         RETURNING id, owner_id, content, embedding_attempts",
    )
    .fetch_all(pool)
    .await?;
    let mut done = 0;
    for (id, owner, content, attempts) in rows {
        let Some(user) = identity_of(pool, owner).await? else {
            continue;
        };
        if let Some(vector) = embed(knowledge, gateway, &user, &[content], false)
            .await
            .and_then(|mut v| v.pop())
        {
            // Not if the memory was changed meanwhile.
            sqlx::query("UPDATE memories SET embedding = $2::halfvec WHERE id = $1 AND embedding IS NULL AND embedding_attempts = $3")
                .bind(id)
                .bind(vector)
                .bind(attempts)
                .execute(pool)
                .await?;
            done += 1;
        }
    }
    Ok(done)
}

// ---------------------------------------------------------------------------------
// The API.

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/memory", get(read).post(create).delete(forget_all))
        .route("/api/memory/settings", put(choose))
        .route(
            "/api/memory/topics/{id}",
            patch(rename_topic).delete(remove_topic),
        )
        .route("/api/memory/{id}", patch(update).delete(remove))
        .route("/api/admin/memory", get(admin_read).put(admin_save))
        .with_state(state)
}

fn off() -> ApiError {
    ApiError::feature_off("Memory is off on this server")
}

async fn read(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    let available = settings.enabled && settings.model.is_some() && s.gateway.is_some();
    let chosen = choices(pool, user.id, settings.default_on).await?;
    let memories = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{} ORDER BY m.created_at DESC",
        select()
    )))
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    let topics = sqlx::query(
        "SELECT t.id, t.name, t.kind, COUNT(l.memory_id) AS count FROM memory_topics t
         LEFT JOIN memory_links l ON l.topic_id = t.id WHERE t.owner_id = $1
         GROUP BY t.id ORDER BY count DESC, t.name",
    )
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    Ok(Json(json!({
        "available": available,
        "useMemory": chosen.use_memory,
        "learn": chosen.learn,
        "max": MAX_MEMORIES,
        "memories": memories.iter().map(memory_json).collect::<Vec<_>>(),
        "topics": topics.iter().map(|r| json!({
            "id": r.get::<Uuid, _>("id"),
            "name": r.get::<String, _>("name"),
            "kind": r.get::<String, _>("kind"),
            "count": r.get::<i64, _>("count"),
        })).collect::<Vec<_>>(),
    })))
}

/// Person $1's memories, each with the project it is in while they may use it.
fn select() -> String {
    format!(
        "SELECT m.id, m.kind, m.content, m.origin, m.pinned, m.uses, m.used_at, m.created_at, m.updated_at,
           m.source_conversation_id, c.title AS source_title,
           COALESCE((SELECT array_agg(l.topic_id) FROM memory_links l WHERE l.memory_id = m.id), '{{}}') AS topics,
           p.id AS project_id, p.name AS project_name, p.color AS project_color,
           m.project_id IS NOT NULL AND p.id IS NULL AS project_unavailable
         FROM memories m LEFT JOIN conversations c ON c.id = m.source_conversation_id AND c.owner_id = m.owner_id
         LEFT JOIN projects p ON p.id = m.project_id AND {}
         WHERE m.owner_id = $1",
        crate::projects::VISIBLE
    )
}

fn memory_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": r.get::<Uuid, _>("id"),
        "kind": r.get::<String, _>("kind"),
        "content": r.get::<String, _>("content"),
        "origin": r.get::<String, _>("origin"),
        "pinned": r.get::<bool, _>("pinned"),
        "uses": r.get::<i32, _>("uses"),
        "usedAt": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("used_at"),
        "createdAt": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        "updatedAt": r.get::<chrono::DateTime<chrono::Utc>, _>("updated_at"),
        "source": r.get::<Option<Uuid>, _>("source_conversation_id").map(|id| json!({
            "conversationId": id,
            "title": r.get::<Option<String>, _>("source_title"),
        })),
        "topics": r.get::<Vec<Uuid>, _>("topics"),
        // Null with projectUnavailable false: general, given to every chat.
        "projectId": r.get::<Option<Uuid>, _>("project_id"),
        "projectName": r.get::<Option<String>, _>("project_name"),
        "projectColor": r.get::<Option<String>, _>("project_color"),
        // In a project the person can no longer use: given to no chat until moved.
        "projectUnavailable": r.get::<bool, _>("project_unavailable"),
    })
}

async fn one(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Value, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{} AND m.id = $2", select())))
        .bind(owner)
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(memory_json(&row))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct Choose {
    use_memory: bool,
    learn: bool,
}

async fn choose(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Choose>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    sqlx::query(
        "INSERT INTO memory_choices (user_id, use_memory, learn) VALUES ($1, $2, $3)
         ON CONFLICT (user_id) DO UPDATE SET use_memory = $2, learn = $3, updated_at = NOW()",
    )
    .bind(user.id)
    .bind(body.use_memory)
    .bind(body.learn)
    .execute(&s.store.pool)
    .await?;
    Ok(Json(
        json!({"useMemory": body.use_memory, "learn": body.learn}),
    ))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct Input {
    content: Option<String>,
    kind: Option<String>,
    pinned: Option<bool>,
    /// Topic names; absent keeps the topics, and on a new memory lets the model choose.
    topics: Option<Vec<String>>,
    /// The project whose chats alone get the memory, one the person may use; null makes
    /// it general. Absent keeps it where it is, and makes a new memory general.
    #[serde(default, deserialize_with = "some")]
    project_id: Option<Option<Uuid>>,
}

/// Keeps "absent" (None) apart from "null" (Some(None)).
fn some<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<Uuid>>, D::Error> {
    Option::<Uuid>::deserialize(d).map(Some)
}

fn kind_of(kind: Option<&str>) -> Result<Option<String>, ApiError> {
    match kind {
        None => Ok(None),
        Some(k) if KINDS.contains(&k) => Ok(Some(k.to_owned())),
        Some(_) => Err(ApiError::bad(
            "Kind must be about, work, preference or goal",
        )),
    }
}

/// Topic names with the kind of an existing topic of that name, or "topic".
async fn named_topics(
    pool: &PgPool,
    owner: Uuid,
    names: &[String],
) -> Result<Vec<(String, String)>, ApiError> {
    if names.len() > 3 {
        return Err(ApiError::bad("A memory is about three topics at most"));
    }
    let mut out = vec![];
    for name in names {
        let Some(name) = topic_name(name) else {
            continue;
        };
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM memory_topics WHERE owner_id = $1 AND lower(name) = lower($2)",
        )
        .bind(owner)
        .bind(&name)
        .fetch_optional(pool)
        .await?;
        out.push((name, kind.unwrap_or_else(|| "topic".into())));
    }
    Ok(out)
}

async fn create(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Input>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    if !settings.enabled {
        return Err(off());
    }
    let content = body
        .content
        .as_deref()
        .and_then(clean)
        .ok_or_else(|| ApiError::bad("Write what Chat should remember"))?;
    let kind = kind_of(body.kind.as_deref())?;
    let project = body.project_id.flatten();
    if let Some(project) = project {
        crate::board::visible(pool, user.id, project).await?;
    }
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memories WHERE owner_id = $1")
        .bind(user.id)
        .fetch_one(pool)
        .await?;
    if total >= MAX_MEMORIES {
        return Err(ApiError::bad(format!(
            "Memory is full ({MAX_MEMORIES}). Delete some memories first."
        )));
    }
    let topics = match &body.topics {
        Some(names) => Some(named_topics(pool, user.id, names).await?),
        None => None,
    };
    let vector = match (&s.knowledge, &s.gateway) {
        (Some(k), Some(g)) => embed(k, g, &user, std::slice::from_ref(&content), false)
            .await
            .and_then(|mut v| v.pop()),
        _ => None,
    };
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO memories (id, owner_id, kind, content, origin, pinned, embedding, project_id)
         VALUES ($1, $2, $3, $4, 'added', $5, $6::halfvec, $7)",
    )
    .bind(id)
    .bind(user.id)
    .bind(kind.as_deref().unwrap_or("about"))
    .bind(&content)
    .bind(body.pinned.unwrap_or(false))
    .bind(vector)
    .bind(project)
    .execute(pool)
    .await?;
    if let Some(topics) = &topics {
        link(pool, user.id, id, topics).await?;
    }
    let fill = Tagging {
        kind: kind.is_none(),
        topics: topics.as_ref().is_none_or(|t| t.is_empty()),
    };
    if fill.kind || fill.topics {
        if let (Some(gateway), Some(model)) = (s.gateway.clone(), settings.model.clone()) {
            tokio::spawn(tag(
                pool.clone(),
                gateway,
                model,
                user.clone(),
                id,
                content,
                fill,
            ));
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({"memory": one(pool, user.id, id).await?})),
    ))
}

async fn update(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Input>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let kind = kind_of(body.kind.as_deref())?;
    let content = match &body.content {
        Some(text) => Some(clean(text).ok_or_else(|| ApiError::bad("A memory can't be empty"))?),
        None => None,
    };
    let current: Option<String> =
        sqlx::query_scalar("SELECT content FROM memories WHERE id = $1 AND owner_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(pool)
            .await?;
    let current = current.ok_or_else(ApiError::not_found)?;
    if let Some(Some(project)) = body.project_id {
        crate::board::visible(pool, user.id, project).await?;
    }
    let changed = content.filter(|c| *c != current);
    let vector = match (&changed, &s.knowledge, &s.gateway) {
        (Some(text), Some(k), Some(g)) => embed(k, g, &user, std::slice::from_ref(text), false)
            .await
            .and_then(|mut v| v.pop()),
        _ => None,
    };
    sqlx::query(
        "UPDATE memories SET
           content = COALESCE($3, content),
           kind = COALESCE($4, kind),
           pinned = COALESCE($5, pinned),
           embedding = CASE WHEN $3 IS NULL THEN embedding ELSE $6::halfvec END,
           embedding_attempts = CASE WHEN $3 IS NULL THEN embedding_attempts ELSE 0 END,
           project_id = CASE WHEN $7 THEN $8 ELSE project_id END,
           updated_at = NOW()
         WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(changed)
    .bind(kind)
    .bind(body.pinned)
    .bind(vector)
    .bind(body.project_id.is_some())
    .bind(body.project_id.flatten())
    .execute(pool)
    .await?;
    if let Some(names) = &body.topics {
        let topics = named_topics(pool, user.id, names).await?;
        sqlx::query("DELETE FROM memory_links WHERE memory_id = $1")
            .bind(id)
            .execute(pool)
            .await?;
        link(pool, user.id, id, &topics).await?;
        prune_topics(pool, user.id).await?;
    }
    Ok(Json(json!({"memory": one(pool, user.id, id).await?})))
}

async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let done = sqlx::query("DELETE FROM memories WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&s.store.pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    prune_topics(&s.store.pool, user.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_all(State(s): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let mut tx = s.store.pool.begin().await?;
    sqlx::query("DELETE FROM memories WHERE owner_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM memory_topics WHERE owner_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct TopicRemoval {
    /// Also delete the memories about the topic.
    memories: Option<bool>,
}

async fn remove_topic(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<TopicRemoval>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let mut tx = s.store.pool.begin().await?;
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM memory_topics WHERE id = $1 AND owner_id = $2)",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !mine {
        return Err(ApiError::not_found());
    }
    let forgotten = if q.memories.unwrap_or(false) {
        sqlx::query(
            "DELETE FROM memories WHERE owner_id = $1
             AND id IN (SELECT memory_id FROM memory_links WHERE topic_id = $2)",
        )
        .bind(user.id)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
    } else {
        0
    };
    sqlx::query("DELETE FROM memory_topics WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    prune_topics(&s.store.pool, user.id).await?;
    Ok(Json(json!({"forgotten": forgotten})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TopicPatch {
    name: Option<String>,
    kind: Option<String>,
}

/// Renames a topic, or changes its kind. A new name that another topic has already
/// merges the two.
async fn rename_topic(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<TopicPatch>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let kind = match body.kind.as_deref() {
        None => None,
        Some(k) if TOPIC_KINDS.contains(&k) => Some(k.to_owned()),
        Some(_) => {
            return Err(ApiError::bad(
                "Kind must be project, tool, field, course or topic",
            ))
        }
    };
    let name = match &body.name {
        Some(name) => Some(topic_name(name).ok_or_else(|| ApiError::bad("Give the topic a name"))?),
        None => None,
    };
    let mut tx = s.store.pool.begin().await?;
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM memory_topics WHERE id = $1 AND owner_id = $2)",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !mine {
        return Err(ApiError::not_found());
    }
    let mut kept = id;
    if let Some(name) = &name {
        let other: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM memory_topics WHERE owner_id = $1 AND lower(name) = lower($2) AND id <> $3",
        )
        .bind(user.id)
        .bind(name)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        match other {
            Some(other) => {
                sqlx::query(
                    "INSERT INTO memory_links (memory_id, topic_id)
                     SELECT memory_id, $2 FROM memory_links WHERE topic_id = $1 ON CONFLICT DO NOTHING",
                )
                .bind(id)
                .bind(other)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM memory_topics WHERE id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                kept = other;
            }
            None => {
                sqlx::query("UPDATE memory_topics SET name = $2 WHERE id = $1")
                    .bind(id)
                    .bind(name)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    if let Some(kind) = &kind {
        sqlx::query("UPDATE memory_topics SET kind = $2 WHERE id = $1")
            .bind(kept)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"id": kept})))
}

async fn admin_read(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    s.auth.require_admin(&headers, false).await?;
    let settings = settings(&s.store.pool).await?;
    let (people, memories): (i64, i64) =
        sqlx::query_as("SELECT COUNT(DISTINCT owner_id), COUNT(*) FROM memories")
            .fetch_one(&s.store.pool)
            .await?;
    Ok(Json(admin_json(&settings, people, memories, &s)))
}

/// Write the memory settings and the audit row that says who changed them.
async fn save_settings(
    pool: &PgPool,
    admin: Uuid,
    enabled: bool,
    default_on: bool,
    model: Option<String>,
) -> Result<Settings, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let saved: Settings = sqlx::query_as(
        "UPDATE memory_settings SET enabled = $1, default_on = $2, model = $3, updated_at = NOW()
         WHERE id RETURNING enabled, default_on, model",
    )
    .bind(enabled)
    .bind(default_on)
    .bind(model)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        Some(admin),
        Action::MEMORY_UPDATE,
        Target::site(),
        json!({"enabled": saved.enabled, "defaultOn": saved.default_on, "model": saved.model}),
    )
    .await?;
    tx.commit().await?;
    Ok(saved)
}

fn admin_json(settings: &Settings, people: i64, memories: i64, s: &AppState) -> Value {
    json!({
        "enabled": settings.enabled,
        "defaultOn": settings.default_on,
        "model": settings.model,
        "people": people,
        "memories": memories,
        "gateway": s.gateway.is_some(),
        "embeddings": s.knowledge.is_some(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct AdminPatch {
    enabled: bool,
    default_on: bool,
    model: Option<String>,
}

async fn admin_save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AdminPatch>,
) -> Result<Json<Value>, ApiError> {
    let admin = s.auth.require_admin(&headers, true).await?;
    let model = model_name(body.model)?;
    if body.enabled && model.is_none() {
        return Err(ApiError::bad("Choose the model that keeps memories"));
    }
    if body.enabled && s.gateway.is_none() {
        return Err(ApiError::bad(
            "Memory asks models through the gateway; connect one first",
        ));
    }
    let saved = save_settings(
        &s.store.pool,
        admin.id,
        body.enabled,
        body.default_on,
        model,
    )
    .await?;
    let (people, memories): (i64, i64) =
        sqlx::query_as("SELECT COUNT(DISTINCT owner_id), COUNT(*) FROM memories")
            .fetch_one(&s.store.pool)
            .await?;
    Ok(Json(admin_json(&saved, people, memories, &s)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Database;

    #[test]
    fn the_prompt_says_how_remembering_works_whenever_chat_learns() {
        let learns_only = Recall {
            items: Vec::new(),
            learns: true,
        };
        assert!(!learns_only.recalled());
        let text = learns_only.prompt();
        assert!(text.contains(LEARNS_NOTE), "{text}");
        assert!(!text.contains("earlier chats"), "{text}");

        let recalled = Recall {
            items: vec![(Uuid::nil(), "You use Sol".into(), false)],
            learns: false,
        };
        assert!(recalled.recalled());
        let text = recalled.prompt();
        assert!(text.contains("\n- You use Sol"), "{text}");
        assert!(!text.contains(LEARNS_NOTE), "{text}");
    }

    #[tokio::test]
    async fn saving_the_settings_records_who_changed_them() {
        let Some(db) = Database::new().await else {
            return;
        };
        let admin = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, username, display_name, role, password_hash) VALUES ($1, 'ana', 'Ana', 'admin', 'x')")
            .bind(admin)
            .execute(&db.pool)
            .await
            .unwrap();
        let saved = save_settings(&db.pool, admin, true, false, Some("remember-1".into()))
            .await
            .unwrap();
        assert_eq!(
            (saved.enabled, saved.default_on, saved.model.as_deref()),
            (true, false, Some("remember-1"))
        );
        let rows: Vec<(Option<Uuid>, String, String, Value)> =
            sqlx::query_as("SELECT actor_id, action, target_type, metadata FROM audit_events")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            vec![(
                Some(admin),
                Action::MEMORY_UPDATE.name.to_owned(),
                "site".to_owned(),
                json!({"enabled": true, "defaultOn": false, "model": "remember-1"})
            )]
        );
        db.close().await;
    }

    fn answer(content: &str) -> Value {
        json!({"choices":[{"message":{"content":content}}]})
    }

    #[test]
    fn only_a_request_in_so_many_words_is_read_at_once() {
        assert!(asks_to_remember("Remember that I prefer short answers"));
        assert!(asks_to_remember("please forget my old email."));
        assert!(asks_to_remember("Memorise: I use Slurm"));
        assert!(!asks_to_remember("I'm a PhD student in hydrology"));
        assert!(!asks_to_remember("The rememberer pattern in Rust"));
    }

    #[test]
    fn changes_are_read_after_thinking_and_leniently() {
        let got = changes(&answer(
            "<think>they said they teach</think>Sure: {\"add\":[{\"text\":\"You teach CHM 501\",\"kind\":\"work\",\"topics\":[{\"name\":\"CHM 501\",\"kind\":\"course\"},\"chemistry\"]}],\"update\":[{\"id\":\"m2\",\"text\":\"You use Julia\"}],\"forget\":[\"m3\",{\"id\":\"m4\"}]}",
        ))
        .unwrap();
        assert_eq!(got.add.len(), 1);
        assert_eq!(got.add[0].kind, "work");
        assert_eq!(
            got.add[0].topics,
            vec![
                ("CHM 501".to_owned(), "course".to_owned()),
                ("chemistry".to_owned(), "topic".to_owned())
            ]
        );
        assert_eq!(
            got.update,
            vec![("m2".to_owned(), "You use Julia".to_owned())]
        );
        assert_eq!(got.forget, vec!["m3".to_owned(), "m4".to_owned()]);
        assert!(changes(&answer("Nothing to remember.")).is_none());
        assert_eq!(changes(&answer("{}")).unwrap(), Changes::default());
    }

    #[test]
    fn in_a_project_the_models_scope_decides_and_otherwise_the_kind() {
        assert!(stays_in_project(None, "work"));
        assert!(stays_in_project(None, "goal"));
        assert!(!stays_in_project(None, "about"));
        assert!(!stays_in_project(None, "preference"));
        assert!(!stays_in_project(Some(" Everywhere "), "work"));
        assert!(stays_in_project(Some("project"), "preference"));
        assert!(stays_in_project(Some("this project"), "work"));
        assert!(!stays_in_project(Some("this project"), "about"));
        let got = changes(&answer(
            r#"{"add":[{"text":"You use the 2024 split","kind":"work","scope":"everywhere"},{"text":"You like tables","kind":"preference"}]}"#,
        ))
        .unwrap();
        assert_eq!(got.add[0].scope.as_deref(), Some("everywhere"));
        assert_eq!(got.add[1].scope, None);
    }

    #[test]
    fn the_same_memory_ignores_case_and_punctuation() {
        assert!(same("You use PyTorch.", "you use pytorch"));
        assert!(!same("You use PyTorch", "You use JAX"));
    }

    #[test]
    fn newest_messages_fit_the_budget_in_order() {
        let texts: Vec<String> = (0..10)
            .map(|i| format!("{i}{}", "x".repeat(1500)))
            .collect();
        let read = newest_within(&texts, MESSAGE_CHARS, READ_CHARS, false);
        assert_eq!(
            read.iter().map(|t| t.chars().count()).sum::<usize>(),
            READ_CHARS
        );
        assert!(read.last().unwrap().starts_with('9'));
        assert!(read.first().unwrap().starts_with('6'));
    }

    #[test]
    fn topic_names_are_trimmed() {
        assert_eq!(topic_name("  #Kimi   port. "), Some("Kimi port".into()));
        assert_eq!(topic_name("  "), None);
    }
}
