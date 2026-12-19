//! The person's preview console: what the app in their open preview logged, as the
//! preview's `console.js` passes it to Chat's page and the page sends it here, so the
//! model can read it with check_preview. It is a live view like a terminal's
//! scrollback, not a record: one row per workspace holds the latest entries only,
//! each write replaces the oldest beyond the window, the person's Clear empties it,
//! and it goes with the workspace.
use super::{manager, Sandboxes};
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

/// Entries kept per workspace, newest last.
const KEPT: usize = 200;
/// Text kept per workspace across its entries; the oldest go first.
const KEPT_BYTES: usize = 64 * 1024;
/// Characters per entry, as the preview's script clips them too.
const CLIP: usize = 2000;
/// Entries in one write: a page load sends at most 300 before saying it dropped more.
const PER_WRITE: usize = 310;
/// Writes per workspace per minute. The page sends about once a second while the app
/// logs; this only slows a page that floods it.
const WRITES_PER_MINUTE: i32 = 120;
pub const LEVELS: [&str; 5] = ["error", "warning", "info", "log", "debug"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Append {
    page: String,
    entries: Vec<Incoming>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Incoming {
    level: String,
    text: String,
    /// When the page logged it, in milliseconds since the epoch by the person's clock.
    #[serde(default)]
    at: Option<f64>,
}

/// A page load's id as the preview's script makes it.
fn valid_page(page: &str) -> bool {
    page.len() <= 64
        && page
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Text as it is kept: at most `CLIP` characters, without NUL, which Postgres's
/// jsonb refuses.
fn clip(text: &str) -> String {
    let mut out: String = text.chars().filter(|c| *c != '\0').take(CLIP + 1).collect();
    if out.chars().count() > CLIP {
        out = out.chars().take(CLIP - 1).collect();
        out.push('…');
    }
    out
}

/// Checks what the page sent and makes it the entries to keep.
fn clean(append: Append) -> Result<(String, Vec<Value>), ApiError> {
    if !valid_page(&append.page) || append.page.is_empty() {
        return Err(ApiError::bad("Unknown page"));
    }
    if append.entries.len() > PER_WRITE {
        return Err(ApiError::bad(format!(
            "Send at most {PER_WRITE} entries at a time"
        )));
    }
    let mut entries = Vec::with_capacity(append.entries.len());
    for entry in append.entries {
        if !LEVELS.contains(&entry.level.as_str()) {
            return Err(ApiError::bad("Unknown console level"));
        }
        let at = entry
            .at
            .filter(|n| n.is_finite() && *n > 0.0 && *n < 1e14)
            .map(|n| n as i64);
        entries
            .push(json!({"page":append.page,"level":entry.level,"text":clip(&entry.text),"at":at}));
    }
    Ok((append.page, entries))
}

fn text_len(entry: &Value) -> usize {
    entry["text"].as_str().map_or(0, str::len)
}

/// The kept entries after `new` arrive: the last `KEPT`, and fewer when their text
/// passes `KEPT_BYTES`.
fn merge(mut kept: Vec<Value>, new: Vec<Value>) -> Vec<Value> {
    kept.extend(new);
    if kept.len() > KEPT {
        kept.drain(..kept.len() - KEPT);
    }
    let mut total: usize = kept.iter().map(text_len).sum();
    let mut drop = 0;
    while total > KEPT_BYTES && drop < kept.len() {
        total -= text_len(&kept[drop]);
        drop += 1;
    }
    kept.drain(..drop);
    kept
}

/// Adds a page's entries to its workspace's console. Refused for a while once the
/// workspace's page has written `WRITES_PER_MINUTE` times in a minute.
pub async fn append(
    pool: &PgPool,
    sandbox: Uuid,
    page: &str,
    new: Vec<Value>,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO sandbox_consoles(sandbox_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(sandbox)
        .execute(&mut *tx)
        .await?;
    let (entries, writes, fresh): (Value, i32, bool) = sqlx::query_as(
        "SELECT entries, writes, window_started_at > NOW() - INTERVAL '1 minute' FROM sandbox_consoles WHERE sandbox_id=$1 FOR UPDATE",
    )
    .bind(sandbox)
    .fetch_one(&mut *tx)
    .await?;
    if fresh && writes >= WRITES_PER_MINUTE {
        return Err(ApiError::too_many(
            "The preview is logging faster than Chat keeps. Some of it was not kept.",
        ));
    }
    let kept = match entries {
        Value::Array(kept) => kept,
        _ => vec![],
    };
    let entries = merge(kept, new);
    sqlx::query(
        "UPDATE sandbox_consoles SET page=$2, entries=$3, \
         writes=CASE WHEN window_started_at > NOW() - INTERVAL '1 minute' THEN writes+1 ELSE 1 END, \
         window_started_at=CASE WHEN window_started_at > NOW() - INTERVAL '1 minute' THEN window_started_at ELSE NOW() END, \
         updated_at=NOW() WHERE sandbox_id=$1",
    )
    .bind(sandbox)
    .bind(page)
    .bind(Value::Array(entries))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Empties a workspace's console, as the person's Clear does.
pub async fn clear(pool: &PgPool, sandbox: Uuid) -> Result<(), ApiError> {
    sqlx::query("DELETE FROM sandbox_consoles WHERE sandbox_id=$1")
        .bind(sandbox)
        .execute(pool)
        .await?;
    Ok(())
}

/// A workspace's console as kept: its entries, oldest first, and when it last changed.
pub struct Kept {
    pub entries: Vec<Value>,
    pub updated_at: DateTime<Utc>,
}

pub async fn read(pool: &PgPool, sandbox: Uuid) -> Result<Option<Kept>, ApiError> {
    let row: Option<(Value, DateTime<Utc>)> =
        sqlx::query_as("SELECT entries, updated_at FROM sandbox_consoles WHERE sandbox_id=$1")
            .bind(sandbox)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(entries, updated_at)| Kept {
        entries: match entries {
            Value::Array(entries) => entries,
            _ => vec![],
        },
        updated_at,
    }))
}

/// How long ago, in words.
pub fn ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - then).num_seconds().max(0);
    let (n, unit) = match seconds {
        0..=9 => return "just now".into(),
        10..=59 => (seconds, "second"),
        60..=3599 => (seconds / 60, "minute"),
        3600..=86_399 => (seconds / 3600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The person's console for the model, in at most about `limit` bytes: the newest
/// entries win, and a line marks each new page load.
pub fn for_model(kept: Option<&Kept>, now: DateTime<Utc>, limit: usize) -> String {
    let Some(kept) = kept.filter(|k| !k.entries.is_empty()) else {
        return "The person's own preview has logged nothing that Chat kept (it is captured while the preview is open in their Console tab).".into();
    };
    let mut lines: Vec<String> = vec![];
    let mut size = 0;
    let mut page = kept
        .entries
        .last()
        .and_then(|e| e["page"].as_str())
        .unwrap_or("")
        .to_owned();
    let mut left_out = 0;
    for (index, entry) in kept.entries.iter().enumerate().rev() {
        let this = entry["page"].as_str().unwrap_or("");
        let mut block = vec![];
        if this != page {
            block.push("--- page loaded ---".to_owned());
            page = this.to_owned();
        }
        let text = entry["text"].as_str().unwrap_or("");
        block.push(format!(
            "{}: {}",
            entry["level"].as_str().unwrap_or("log"),
            text
        ));
        let cost: usize = block.iter().map(|l| l.len() + 1).sum();
        if size + cost > limit {
            left_out = index + 1;
            break;
        }
        size += cost;
        // Read backwards, so the marker goes before the older page's entry here and
        // after it once the lines are turned the right way round.
        lines.extend(block);
    }
    lines.reverse();
    let errors = kept
        .entries
        .iter()
        .filter(|e| e["level"] == "error")
        .count();
    let warnings = kept
        .entries
        .iter()
        .filter(|e| e["level"] == "warning")
        .count();
    let mut out = format!(
        "The person's own preview (their browser), updated {}: {} entr{}, {} error{}, {} warning{}.\n",
        ago(kept.updated_at, now),
        kept.entries.len(),
        if kept.entries.len() == 1 { "y" } else { "ies" },
        errors,
        if errors == 1 { "" } else { "s" },
        warnings,
        if warnings == 1 { "" } else { "s" },
    );
    if left_out > 0 {
        out.push_str(&format!("({left_out} earlier entries left out.)\n"));
    }
    out.push_str(&lines.join("\n"));
    out
}

pub(super) async fn append_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Append>,
) -> Result<StatusCode, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let sandbox = owned(&sandboxes, user.id, id).await?;
    let (page, entries) = clean(body)?;
    append(&s.store.pool, sandbox, &page, entries).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn clear_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let sandbox = owned(&sandboxes, user.id, id).await?;
    clear(&s.store.pool, sandbox).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The id of the person's own workspace in the conversation.
async fn owned(sandboxes: &Sandboxes, owner: Uuid, conversation: Uuid) -> Result<Uuid, ApiError> {
    Ok(sandboxes
        .get(owner, conversation)
        .await?
        .ok_or_else(ApiError::not_found)?
        .id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Value {
        json!({"page":"p1","level":"log","text":text,"at":null})
    }

    #[test]
    fn what_the_page_sends_is_checked_and_clipped() {
        let append = |page: &str, entries: Value| -> Result<(String, Vec<Value>), ApiError> {
            clean(serde_json::from_value(json!({"page":page,"entries":entries})).unwrap())
        };
        let long = "x".repeat(5000);
        let (page, entries) = append(
            "abc-1_2",
            json!([{"level":"error","text":long,"at":1.7e12},{"level":"log","text":"a\u{0}b"}]),
        )
        .unwrap();
        assert_eq!(page, "abc-1_2");
        assert_eq!(entries[0]["text"].as_str().unwrap().chars().count(), CLIP);
        assert!(entries[0]["text"].as_str().unwrap().ends_with('…'));
        assert_eq!(entries[0]["at"], 1_700_000_000_000i64);
        assert_eq!(entries[1]["text"], "ab");
        assert_eq!(entries[1]["at"], Value::Null);
        assert!(append("", json!([])).is_err());
        assert!(append("a b", json!([])).is_err());
        assert!(append(&"a".repeat(65), json!([])).is_err());
        assert!(append("p", json!([{"level":"fatal","text":"x"}])).is_err());
        let many: Vec<Value> = (0..PER_WRITE + 1)
            .map(|_| json!({"level":"log","text":"x"}))
            .collect();
        assert!(append("p", json!(many)).is_err());
        // Unknown fields are refused rather than kept.
        assert!(serde_json::from_value::<Append>(
            json!({"page":"p","entries":[{"level":"log","text":"x","html":"<b>"}]})
        )
        .is_err());
    }

    #[test]
    fn the_console_keeps_a_bounded_window() {
        let kept: Vec<Value> = (0..150).map(|n| entry(&format!("old {n}"))).collect();
        let new: Vec<Value> = (0..100).map(|n| entry(&format!("new {n}"))).collect();
        let merged = merge(kept, new);
        assert_eq!(merged.len(), KEPT);
        assert_eq!(merged[0]["text"], "old 50");
        assert_eq!(merged[KEPT - 1]["text"], "new 99");
        let big: Vec<Value> = (0..100).map(|_| entry(&"y".repeat(2000))).collect();
        let merged = merge(vec![entry("first")], big);
        let total: usize = merged.iter().map(text_len).sum();
        assert!(total <= KEPT_BYTES, "{total}");
        assert_eq!(merged.last().unwrap()["text"].as_str().unwrap().len(), 2000);
    }

    #[test]
    fn the_model_reads_the_newest_entries_with_page_loads_marked() {
        let now = Utc::now();
        let kept = Kept {
            entries: vec![
                json!({"page":"a","level":"log","text":"first load","at":null}),
                json!({"page":"b","level":"error","text":"Uncaught boom","at":null}),
                json!({"page":"b","level":"warning","text":"careful","at":null}),
            ],
            updated_at: now - chrono::Duration::minutes(2),
        };
        let text = for_model(Some(&kept), now, 4000);
        assert!(text.contains("updated 2 minutes ago"), "{text}");
        assert!(text.contains("1 error, 1 warning"), "{text}");
        let order: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(
            order,
            [
                "log: first load",
                "--- page loaded ---",
                "error: Uncaught boom",
                "warning: careful"
            ]
        );
        let short = for_model(Some(&kept), now, 40);
        assert!(short.contains("earlier entries left out"), "{short}");
        assert!(short.ends_with("warning: careful"), "{short}");
        assert!(for_model(None, now, 4000).contains("logged nothing"));
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(now - chrono::Duration::hours(1), now), "1 hour ago");
    }
}
