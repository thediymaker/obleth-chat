//! Globus: finding collections, listing a folder, and starting, following and
//! cancelling transfers between collections, through the Globus Transfer API as the
//! person. Chat is not a Globus collection: Globus moves the data between the two
//! collections. Only a text file the model reads or writes passes through Chat
//! (files.rs). An installation has at most one Globus connection,
//! shared, set up by an administrator with an app registered with Globus; each person
//! connects their own Globus account to it (auth.rs).
//!
//! A transfer started from a chat is recorded in `globus_transfers`, so the reply's
//! card can keep asking Chat, and Chat Globus, how it is going after the turn ends.
//! When Globus needs more from the person (consent for a collection, a fresh sign-in
//! or a particular identity), the tool says so in words and leaves a card with a
//! button that sends them through Globus again.
//!
//! What Globus sends back (collection names, file names, its messages) is data shown
//! to the model and the person, never instructions; tokens and the app's secret never
//! reach the model, the page or a log.
pub mod auth;
mod files;
pub mod steps;

use super::{mcp::Tool, output, Connections};
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use url::Url;
use uuid::Uuid;

pub use auth::{App, Tokens};

/// Where Globus is. These never change in service; tests point them at a stand-in.
#[derive(Clone, Debug)]
pub struct Hosts {
    /// Globus Auth.
    pub auth: Url,
    /// The Transfer API, with its version.
    pub transfer: Url,
}
impl Default for Hosts {
    fn default() -> Self {
        Self {
            auth: Url::parse("https://auth.globus.org/").expect("a valid address"),
            transfer: Url::parse("https://transfer.api.globus.org/v0.10/")
                .expect("a valid address"),
        }
    }
}
impl Hosts {
    /// Both addresses, each ending in a slash so paths join under it.
    pub fn new(mut auth: Url, mut transfer: Url) -> Self {
        for url in [&mut auth, &mut transfer] {
            if !url.path().ends_with('/') {
                let path = format!("{}/", url.path());
                url.set_path(&path);
            }
        }
        Self { auth, transfer }
    }
}

/// What the connections table holds as the address of the Globus connection.
pub const URL: &str = "https://transfer.api.globus.org";
/// The name it has among connections, and its tools' prefix.
pub const NAME: &str = "Globus";
/// Where a person sees one of their transfers on Globus's own site.
const ACTIVITY: &str = "https://app.globus.org/activity/";
/// Where the person connects, connects again or switches Globus off.
pub const PAGE: &str = "Settings › Connections";

const TIMEOUT: Duration = Duration::from_secs(30);
/// The most Chat reads of one Globus answer.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// Waits before trying again, doubling: Globus asks clients over its rate limit (20
/// requests a second per identity) to back off exponentially.
const BACKOFF: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
/// A wait asked for by Globus (Retry-After) is kept to this.
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// Requests that failed in transit, or found Globus briefly unavailable, are sent
/// again this many times. Every Transfer request Chat makes can be: a transfer is
/// submitted with the same submission id each time, so Globus starts it once.
const RESENT: usize = 3;

/// Why a transfer was not sent: Chat could not save it first.
const UNRECORDED: &str = "Chat could not record the transfer before starting it. Nothing was started; try again shortly.";

/// The entries of one folder the model gets; the rest are counted.
const LISTED: usize = 200;
/// The entries Chat asks Globus for at once.
const LISTED_ASKED: usize = 1000;
/// The most items one transfer may name, so the person can read them all.
const MAX_ITEMS: usize = 100;
/// A path, as Chat passes it on.
const MAX_PATH: usize = 1024;
/// The longest label Globus takes.
const MAX_LABEL: usize = 128;
/// How long the wait tool may wait at most, and by default.
pub(super) const WAIT_MAX: u64 = 900;
const WAIT_DEFAULT: u64 = 300;
/// The wait checks the task this often at first, then less often, up to a minute.
const WAIT_FIRST: Duration = Duration::from_secs(5);
const WAIT_LONGEST: Duration = Duration::from_secs(60);
/// A card asking more often than this gets what Chat last read.
const CARD_FRESH: Duration = Duration::from_secs(5);

fn tool(
    name: &str,
    title: &str,
    description: &str,
    read_only: bool,
    properties: Value,
    required: &[&str],
) -> Tool {
    Tool {
        name: name.into(),
        title: Some(title.into()),
        description: description.into(),
        input_schema: json!({"type":"object","properties":properties,"required":required}),
        read_only,
        additive: false,
    }
}

/// Globus's tools. Finding, listing and following never ask; starting and
/// cancelling a transfer wait for the person.
pub fn tools() -> Vec<Tool> {
    let task = json!({"task_id":{"type":"string","description":"The transfer's task id"}});
    vec![
        tool("collections", "Find collections", "Find Globus collections by name or description. scope: all (every collection you can see, and needs a query), mine (collections you manage), recent (ones you used recently) or shared (shared with you). Gives each collection's id, which the other tools take.", true, json!({
            "query":{"type":"string","description":"Words in the collection's name or description"},
            "scope":{"type":"string","enum":["all","mine","recent","shared"],"description":"Defaults to all"},
            "limit":{"type":"integer","minimum":1,"maximum":50,"description":"Defaults to 20"}
        }), &[]),
        tool("list", "List folder", "List one folder on a collection, shown to the person as a card they can browse: each entry's name, whether it is a folder, its size and when it changed. Without a path, the collection's default folder: often your home folder on a mapped collection, / on a guest collection. A large folder lists in pages: pass offset for the next.", true, json!({
            "collection_id":{"type":"string"},
            "path":{"type":"string","description":"An absolute path, or ~/ for your home folder where the collection has one"},
            "show_hidden":{"type":"boolean","description":"Also list names starting with a dot"},
            "offset":{"type":"integer","minimum":0,"description":"Skip this many entries"}
        }), &["collection_id"]),
        tool("read", "Read file", "Read a text file on a collection, such as a log, a script, a table or a job's output: up to 40 KB at a time. from_end reads the last part, for logs; offset reads on from a byte. The first file on a collection may ask the person for consent. Data and large files go by transfer.", true, json!({
            "collection_id":{"type":"string"},
            "path":{"type":"string","description":"The file's absolute path, or ~/… in the home folder"},
            "from_end":{"type":"boolean","description":"Read the end of the file instead of the start"},
            "offset":{"type":"integer","minimum":0,"description":"Start at this byte"}
        }), &["collection_id","path"]),
        tool("write", "Write file", "Write a text file on a collection, such as a job script, an input file or a summary of results: at most 1 MB. The folder must exist. A file already there is left alone unless overwrite is true.", false, json!({
            "collection_id":{"type":"string"},
            "path":{"type":"string","description":"The file's absolute path, or ~/… in the home folder"},
            "content":{"type":"string","description":"The whole file"},
            "overwrite":{"type":"boolean","description":"Replace the file when it exists"}
        }), &["collection_id","path","content"]),
        tool("make_folder", "Make folder", "Make a new folder on a collection. Its parent must exist.", false, json!({
            "collection_id":{"type":"string"},
            "path":{"type":"string","description":"The new folder's absolute path, or ~/… in the home folder"}
        }), &["collection_id","path"]),
        tool("transfer", "Start transfer", "Start a Globus transfer from one collection to another, as your account: Globus moves the data, Chat moves none. Files at the destination with the same names are replaced, unless sync_level skips them. Each file is checked against its checksum after copying unless verify_checksum is false. Globus runs up to three of your transfers at a time and queues the rest. Returns the task id at once; follow it with status or wait.", false, json!({
            "source_collection":{"type":"string","description":"The source collection's id"},
            "destination_collection":{"type":"string","description":"The destination collection's id"},
            "items":{"type":"array","minItems":1,"maxItems":MAX_ITEMS,"items":{"type":"object","properties":{
                "source_path":{"type":"string"},
                "destination_path":{"type":"string"},
                "recursive":{"type":"boolean","description":"True for a folder and everything in it"}
            },"required":["source_path","destination_path"]}},
            "label":{"type":"string","maxLength":MAX_LABEL,"description":"A short name for the transfer, shown on Globus"},
            "sync_level":{"type":"string","enum":["exists","size","mtime","checksum"],"description":"Copy only what is missing at the destination (exists), or also what differs in size (size), is newer (mtime) or has other contents (checksum). Without it every file is copied."},
            "verify_checksum":{"type":"boolean","description":"Check each file's checksum after copying. Defaults to true."}
        }), &["source_collection","destination_collection","items"]),
        tool("status", "Transfer status", "Where one transfer stands: its state, the files and bytes moved of the estimate, the rate, faults and, when it failed or is stuck, why.", true, task.clone(), &["task_id"]),
        tool("transfers", "Recent transfers", "Your most recent Globus transfers, newest first, each with its state.", true, json!({
            "limit":{"type":"integer","minimum":1,"maximum":25,"description":"Defaults to 10"},
            "state":{"type":"string","enum":["ACTIVE","INACTIVE","SUCCEEDED","FAILED"],"description":"Only transfers in this state"}
        }), &[]),
        tool("wait", "Wait for transfer", "Wait until a transfer ends or needs you, for at most seconds (default 300, at most 900), then say where it stands. Call it again to keep waiting, or end your reply: the transfer's card keeps following it.", true, json!({
            "task_id":{"type":"string","description":"The transfer's task id"},
            "seconds":{"type":"integer","minimum":10,"maximum":WAIT_MAX}
        }), &["task_id"]),
        tool("cancel", "Cancel transfer", "Cancel one of your transfers. Files it already copied stay at the destination.", false, task, &["task_id"]),
    ]
}

/// What the model is told the connection is.
pub fn about(identity: Option<&str>) -> String {
    format!(
        "where you act as {}: find collections, list folders, read and write text files on them, and start, follow and cancel transfers between collections. Chat is not a Globus collection and holds none of the data",
        identity.filter(|i| !i.is_empty()).unwrap_or("the person's Globus account")
    )
}

/// Why a call did not get what it asked for.
#[derive(Debug, PartialEq)]
pub enum Failure {
    /// The person has not connected their Globus account.
    NotConnected,
    /// Their refresh token no longer works: revoked, or unused for six months.
    Reconnect,
    /// Globus needs the person's consent to these scopes, for a collection.
    Consent {
        scopes: Vec<String>,
        message: String,
    },
    /// Globus needs a fresh sign-in, a particular identity or the like.
    Authorization {
        parameters: serde_json::Map<String, Value>,
        scopes: Vec<String>,
        message: String,
    },
    /// Globus answered with an error: what it said, as data.
    Refused(String),
    /// Globus could not be reached, or did not take Chat's app.
    Unavailable(String),
}

/// Text from Globus, as data: one line or several, without control characters, at
/// most `chars` characters.
fn clean(text: &str, chars: usize) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(chars)
        .collect();
    let kept = kept.trim().to_owned();
    if text.chars().count() > chars {
        format!("{kept}…")
    } else {
        kept
    }
}
fn line(value: &Value, chars: usize) -> String {
    clean(value.as_str().unwrap_or(""), chars).replace('\n', " ")
}

/// A Globus error answer: what Globus needs from the person, when it needs anything.
/// `required_scopes` comes at the top of a Transfer error and inside
/// `authorization_parameters` in Globus's general error format; both are read.
pub fn need(body: &Value) -> Option<Failure> {
    let first = body["errors"].as_array().and_then(|e| e.first());
    for b in std::iter::once(body).chain(first) {
        let code = b["code"].as_str().unwrap_or("");
        let parameters = b["authorization_parameters"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let inside = parameters.get("required_scopes").unwrap_or(&Value::Null);
        let mut scopes: Vec<String> = [&b["required_scopes"], inside]
            .into_iter()
            .flat_map(|list| list.as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        scopes.dedup();
        let message = clean(
            b["message"]
                .as_str()
                .or(b["detail"].as_str())
                .or(parameters.get("session_message").and_then(Value::as_str))
                .unwrap_or(""),
            600,
        );
        let session = parameters
            .keys()
            .any(|k| k.starts_with("session_") || k == "prompt");
        if code == "AuthorizationRequired" || session {
            return Some(Failure::Authorization {
                parameters,
                scopes,
                message,
            });
        }
        if code == "ConsentRequired" || !scopes.is_empty() {
            return Some(Failure::Consent { scopes, message });
        }
    }
    None
}

/// What an error answer means, when Globus needs nothing from the person.
fn refused(status: u16, body: &Value) -> Failure {
    if let Some(need) = need(body) {
        return need;
    }
    let first = body["errors"].as_array().and_then(|e| e.first());
    let message = [
        &body["message"],
        &first.cloned().unwrap_or(Value::Null)["detail"],
    ]
    .into_iter()
    .find_map(|m| m.as_str().filter(|m| !m.trim().is_empty()))
    .map(|m| clean(m, 600))
    .unwrap_or_default();
    let code = line(&body["code"], 80);
    match (status, message.is_empty()) {
        (401, _) => Failure::Refused(format!(
            "Globus did not accept Chat's sign-in for this person. They can connect again under {PAGE}."
        )),
        (_, true) if code.is_empty() => Failure::Refused(format!("Globus answered HTTP {status}")),
        (_, true) => Failure::Refused(format!("Globus answered {code} (HTTP {status})")),
        (_, false) if code.is_empty() => Failure::Refused(format!("Globus: {message}")),
        (_, false) => Failure::Refused(format!("Globus: {message} ({code})")),
    }
}

/// The collections named in data access scopes, such as
/// `…transfer.api.globus.org:all[*https://auth.globus.org/scopes/<id>/data_access]`.
fn scoped_collections(scopes: &[String]) -> Vec<String> {
    let mut found = vec![];
    for scope in scopes {
        for part in scope.split("/scopes/").skip(1) {
            if let Some(id) = part
                .get(..36)
                .and_then(|id| Uuid::parse_str(id).ok())
                .map(|id| id.to_string())
            {
                if !found.contains(&id) {
                    found.push(id);
                }
            }
        }
    }
    found
}

/// A size in bytes as people read it: "812 B", "4.2 MB", "1.31 TB".
pub fn size(bytes: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes.max(0.0);
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < units.len() {
        value /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{value:.0} B"),
        _ if value >= 100.0 => format!("{value:.0} {}", units[unit]),
        _ if value >= 10.0 => format!("{value:.1} {}", units[unit]),
        _ => format!("{value:.2} {}", units[unit]),
    }
}

/// A collection's kind, in words.
fn kind_words(entity: &str) -> &'static str {
    match entity {
        "GCSv5_mapped_collection" => "mapped collection",
        "GCSv5_guest_collection" => "guest collection",
        "GCP_mapped_collection" => "personal collection",
        "GCP_guest_collection" => "guest collection on a personal computer",
        "GCSv4_host" => "Globus Connect Server 4 endpoint",
        "GCSv4_share" => "shared folder on Globus Connect Server 4",
        _ => "collection",
    }
}

/// A task id or collection id as Globus writes it.
fn id(args: &Value, key: &str, what: &str) -> Result<String, Failure> {
    args[key]
        .as_str()
        .and_then(|s| Uuid::parse_str(s.trim()).ok())
        .map(|id| id.to_string())
        .ok_or_else(|| Failure::Refused(format!("{key} must be {what}'s id, such as 0a1b2c3d-…")))
}

/// The sync levels by the number Globus has for each.
const SYNC_LEVELS: [&str; 4] = ["exists", "size", "mtime", "checksum"];

/// What a sync level does, in words.
fn sync_words(level: Option<&str>) -> &'static str {
    match level {
        Some("exists") => "Copies only files missing at the destination",
        Some("size") => "Copies files missing at the destination or of a different size there, and replaces those",
        Some("mtime") => "Copies files missing at the destination or newer than there, and replaces those",
        Some("checksum") => "Copies files missing at the destination or whose contents differ, and replaces those",
        _ => "Copies every file, and replaces files with the same names at the destination",
    }
}

/// One item of a transfer: a file, or a folder with everything in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub from: String,
    pub to: String,
    pub folder: bool,
}

/// A transfer as the tool will start it.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub source: String,
    pub destination: String,
    pub items: Vec<Item>,
    pub label: Option<String>,
    pub sync: Option<&'static str>,
    pub verify: bool,
}

fn path(value: &Value, what: &str) -> Result<String, String> {
    let path = value.as_str().unwrap_or("");
    if path.trim().is_empty()
        || path.chars().count() > MAX_PATH
        || path.chars().any(char::is_control)
    {
        return Err(format!(
            "Each {what} must be a path of 1 to {MAX_PATH} characters on one line"
        ));
    }
    Ok(path.to_owned())
}

/// Reads a transfer's arguments the one way the card, and the request, read them.
pub fn plan(args: &Value) -> Result<Plan, String> {
    let uuid = |key: &str| {
        args[key]
            .as_str()
            .and_then(|s| Uuid::parse_str(s.trim()).ok())
            .map(|id| id.to_string())
            .ok_or_else(|| format!("{key} must be a collection's id, such as 0a1b2c3d-…"))
    };
    let (source, destination) = (uuid("source_collection")?, uuid("destination_collection")?);
    let listed = args["items"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("items must list at least one source_path and destination_path")?;
    if listed.len() > MAX_ITEMS {
        return Err(format!(
            "One transfer takes at most {MAX_ITEMS} items. Name a folder with recursive, or start several transfers."
        ));
    }
    let mut items = vec![];
    for item in listed {
        let Some(fields) = item.as_object() else {
            return Err(
                "Each item is an object with source_path, destination_path and recursive".into(),
            );
        };
        if let Some(key) = fields
            .keys()
            .find(|k| !["source_path", "destination_path", "recursive"].contains(&k.as_str()))
        {
            return Err(format!(
                "An item has no field named {:?}. It takes source_path, destination_path and recursive.",
                output::head(key, 100)
            ));
        }
        let folder = match &item["recursive"] {
            Value::Bool(folder) => *folder,
            Value::Null => false,
            _ => return Err("recursive must be true or false, without quotes".into()),
        };
        items.push(Item {
            from: path(&item["source_path"], "source_path")?,
            to: path(&item["destination_path"], "destination_path")?,
            folder,
        });
    }
    let label = match &args["label"] {
        Value::Null => None,
        Value::String(label) if label.trim().is_empty() => None,
        Value::String(label)
            if label.chars().count() <= MAX_LABEL && !label.chars().any(char::is_control) =>
        {
            Some(label.trim().to_owned())
        }
        _ => {
            return Err(format!(
                "label must be at most {MAX_LABEL} characters on one line"
            ))
        }
    };
    let sync = match &args["sync_level"] {
        Value::Null => None,
        Value::String(level) => Some(match level.as_str() {
            "exists" => "exists",
            "size" => "size",
            "mtime" => "mtime",
            "checksum" => "checksum",
            _ => return Err("sync_level is exists, size, mtime or checksum".into()),
        }),
        _ => return Err("sync_level is exists, size, mtime or checksum".into()),
    };
    let verify = match &args["verify_checksum"] {
        Value::Bool(verify) => *verify,
        Value::Null => true,
        _ => return Err("verify_checksum must be true or false, without quotes".into()),
    };
    Ok(Plan {
        source,
        destination,
        items,
        label,
        sync,
        verify,
    })
}

impl Plan {
    /// The transfer document Globus takes, with the submission id that makes sending
    /// it again start it once.
    fn document(&self, submission: &str) -> Value {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|i| json!({"DATA_TYPE":"transfer_item","source_path":i.from,"destination_path":i.to,"recursive":i.folder}))
            .collect();
        let mut document = json!({
            "DATA_TYPE": "transfer",
            "submission_id": submission,
            "source_endpoint": self.source,
            "destination_endpoint": self.destination,
            "DATA": items,
            "verify_checksum": self.verify,
        });
        if let Some(label) = &self.label {
            document["label"] = json!(label);
        }
        if let Some(level) = self.sync {
            let number = SYNC_LEVELS.iter().position(|l| *l == level).unwrap_or(0);
            document["sync_level"] = json!(number);
        }
        document
    }

    /// The plan of a document sent before.
    fn of(document: &Value) -> Result<Self, String> {
        let items: Vec<Value> = document["DATA"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| json!({"source_path":i["source_path"],"destination_path":i["destination_path"],"recursive":i["recursive"]}))
            .collect();
        let sync = document["sync_level"]
            .as_u64()
            .and_then(|level| SYNC_LEVELS.get(level as usize));
        plan(&json!({
            "source_collection": document["source_endpoint"],
            "destination_collection": document["destination_endpoint"],
            "items": items,
            "label": document["label"],
            "sync_level": sync,
            "verify_checksum": document["verify_checksum"],
        }))
    }

    /// The options in words, for the card and the model.
    fn notes(&self) -> Vec<String> {
        vec![
            sync_words(self.sync).to_owned(),
            if self.verify {
                "Checks each file's checksum after copying".to_owned()
            } else {
                "Does not check checksums after copying".to_owned()
            },
        ]
    }

    fn items_json(&self) -> Value {
        Value::Array(
            self.items
                .iter()
                .map(|i| json!({"from":i.from,"to":i.to,"folder":i.folder}))
                .collect(),
        )
    }
}

/// A collection as the card names it: its display name, or its id.
fn named(names: &HashMap<String, String>, id: &str) -> String {
    names.get(id).cloned().unwrap_or_else(|| id.to_owned())
}

/// What a change does, for the person asked to allow it: from where to where, each
/// item, and the options in words. Read from the arguments as the tool reads them,
/// with collection names Chat looked up first (`Client::prepare`).
pub fn changes(tool: &str, args: &Value, client: &Client) -> Result<Vec<Value>, String> {
    match tool {
        "transfer" => {
            let plan = plan(args)?;
            let (from, to) = (
                named(&client.names, &plan.source),
                named(&client.names, &plan.destination),
            );
            let what = plan
                .label
                .clone()
                .unwrap_or_else(|| match plan.items.len() {
                    1 => plan.items[0].from.clone(),
                    n => format!("{n} items"),
                });
            let notes = plan.notes();
            let mut facts = vec![json!(["From", from]), json!(["To", to])];
            for (n, item) in plan.items.iter().enumerate().take(20) {
                facts.push(json!([
                    format!("Item {}", n + 1),
                    format!(
                        "{} → {}{}",
                        item.from,
                        item.to,
                        if item.folder {
                            " (folder, with everything in it)"
                        } else {
                            ""
                        }
                    )
                ]));
            }
            facts.push(json!(["Sync", notes[0]]));
            facts.push(json!(["Checksums", notes[1]]));
            Ok(vec![json!({
                "verb": "Transfer",
                "what": what,
                "facts": facts,
                "transfer": {
                    "from": {"id": plan.source, "name": from},
                    "to": {"id": plan.destination, "name": to},
                    "items": plan.items_json(),
                    "label": plan.label,
                    "notes": notes,
                },
            })])
        }
        "write" | "make_folder" => {
            let collection = args["collection_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
                .map(|id| id.to_string())
                .ok_or("collection_id must be the collection's id")?;
            let mut facts = vec![json!(["On", named(&client.names, &collection)])];
            let (verb, what) = if tool == "write" {
                let (at, content, replace) = files::written(args)?;
                facts.push(json!(["Size", size(content.len() as f64)]));
                facts.push(json!([
                    "If it is there",
                    if replace {
                        "Replaces the file"
                    } else {
                        "Writes nothing"
                    }
                ]));
                ("Write", at)
            } else {
                ("Make folder", path(&args["path"], "path")?)
            };
            Ok(vec![json!({"verb": verb, "what": what, "facts": facts})])
        }
        "cancel" => {
            let task = args["task_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s.trim()).ok())
                .map(|id| id.to_string())
                .ok_or("task_id must be the transfer's task id")?;
            let mut facts = vec![json!(["Task", task])];
            let mut what = format!("transfer {task}");
            if let Some(known) = client.tasks.get(&task) {
                if let Some(label) = known["label"].as_str().filter(|l| !l.is_empty()) {
                    what = format!("transfer “{}”", line(&json!(label), 128));
                }
                for (name, key) in [
                    ("From", "source_endpoint_display_name"),
                    ("To", "destination_endpoint_display_name"),
                ] {
                    let shown = line(&known[key], 256);
                    if !shown.is_empty() {
                        facts.push(json!([name, shown]));
                    }
                }
                facts.push(json!(["Now", state_words(known)]));
            }
            facts.push(json!([
                "Note",
                "Files it already copied stay at the destination"
            ]));
            Ok(vec![json!({"verb":"Cancel","what":what,"facts":facts})])
        }
        _ => Ok(vec![]),
    }
}

/// Where a task stands, in a few words for the model.
pub fn state_words(task: &Value) -> String {
    let nice = task["nice_status"].as_str().unwrap_or("");
    let why = line(&task["nice_status_short_description"], 200);
    match task["status"].as_str().unwrap_or("") {
        "SUCCEEDED" => "finished".into(),
        "FAILED" => {
            let code = task["fatal_error"]["code"].as_str().unwrap_or("");
            if code.eq_ignore_ascii_case("CANCELED") || code.eq_ignore_ascii_case("CANCELLED") {
                "cancelled".into()
            } else {
                let description = line(&task["fatal_error"]["description"], 400);
                match description.is_empty() {
                    true => "failed".into(),
                    false => format!("failed: {description}"),
                }
            }
        }
        "INACTIVE" => format!(
            "stopped until the person acts{}",
            if why.is_empty() { String::new() } else { format!(": {why}") }
        ),
        _ if nice.eq_ignore_ascii_case("queued") => {
            "queued: Globus runs three of a person's transfers at a time and starts this one when one ends".into()
        }
        _ if nice.is_empty() || nice.eq_ignore_ascii_case("ok") => "moving".into(),
        _ => format!(
            "moving, but having trouble ({}{}); Globus keeps retrying",
            nice,
            if why.is_empty() { String::new() } else { format!(": {why}") }
        ),
    }
}

/// Whether a task has ended: it neither moves nor waits to.
fn ended(task: &Value) -> bool {
    matches!(task["status"].as_str(), Some("SUCCEEDED" | "FAILED"))
}

/// What the card shows of a task, as Globus last described it.
pub fn progress(task: &Value) -> Value {
    let number = |key: &str| task[key].as_f64();
    let fatal = task["fatal_error"].is_object().then(|| {
        json!({"code": line(&task["fatal_error"]["code"], 80), "description": line(&task["fatal_error"]["description"], 400)})
    });
    json!({
        "status": task["status"].as_str().filter(|s| ["ACTIVE","INACTIVE","SUCCEEDED","FAILED"].contains(s)).unwrap_or("ACTIVE"),
        "niceStatus": line(&task["nice_status"], 80),
        "niceStatusText": line(&task["nice_status_short_description"], 200),
        "isOk": task["is_ok"],
        "files": number("files"),
        "filesTransferred": number("files_transferred"),
        "filesSkipped": number("files_skipped"),
        "directories": number("directories"),
        "bytes": number("bytes_transferred"),
        "totalBytes": number("total_estimated_bytes"),
        "rate": number("effective_bytes_per_second"),
        "faults": number("faults"),
        "subtasks": {
            "total": number("subtasks_total"),
            "succeeded": number("subtasks_succeeded"),
            "failed": number("subtasks_failed"),
            "pending": number("subtasks_pending"),
            "retrying": number("subtasks_retrying"),
            "canceled": number("subtasks_canceled"),
            "expired": number("subtasks_expired"),
        },
        "fatal": fatal,
        "requested": line(&task["request_time"], 40),
        "completed": line(&task["completion_time"], 40),
        "state": state_words(task),
    })
}

/// A task for the model: its state, what it moved, its faults and where to see it.
fn task_text(task: &Value, errors: &[String]) -> String {
    let id = line(&task["task_id"], 40);
    let label = line(&task["label"], 128);
    let mut out = vec![format!(
        "Transfer {id}{}: {}.",
        if label.is_empty() {
            String::new()
        } else {
            format!(" “{label}”")
        },
        state_words(task)
    )];
    out.push(format!(
        "From {} ({}) to {} ({}).",
        line(&task["source_endpoint_display_name"], 256),
        line(&task["source_endpoint_id"], 40),
        line(&task["destination_endpoint_display_name"], 256),
        line(&task["destination_endpoint_id"], 40)
    ));
    let n = |key: &str| task[key].as_f64().unwrap_or(0.0);
    let mut moved = format!(
        "Files: {} of {} moved, {} skipped.",
        n("files_transferred"),
        n("files"),
        n("files_skipped")
    );
    let bytes = n("bytes_transferred");
    match task["total_estimated_bytes"].as_f64().filter(|t| *t > 0.0) {
        Some(total) => moved.push_str(&format!(
            " Data: {} of about {} ({:.0}%; the estimate grows while folders are read).",
            size(bytes),
            size(total),
            (bytes / total * 100.0).min(100.0)
        )),
        None => moved.push_str(&format!(" Data: {} moved.", size(bytes))),
    }
    if let Some(rate) = task["effective_bytes_per_second"]
        .as_f64()
        .filter(|r| *r > 0.0)
    {
        moved.push_str(&format!(" Rate: {}/s.", size(rate)));
    }
    out.push(moved);
    let faults = n("faults");
    if faults > 0.0 {
        out.push(format!(
            "Faults: {faults}. Globus retries most faults by itself; they are fatal only when the transfer fails."
        ));
    }
    let requested = line(&task["request_time"], 40);
    let completed = line(&task["completion_time"], 40);
    if !requested.is_empty() {
        out.push(format!(
            "Requested {requested}{}.",
            if completed.is_empty() {
                String::new()
            } else {
                format!(", ended {completed}")
            }
        ));
    }
    if !errors.is_empty() {
        out.push(format!(
            "Latest errors Globus recorded:\n{}",
            errors.join("\n")
        ));
    }
    out.push(format!("On Globus: {ACTIVITY}{id}"));
    out.join("\n")
}

/// A transfer recorded when a chat started it.
#[derive(sqlx::FromRow, Clone)]
pub struct Recorded {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub connection_id: Uuid,
    pub task_id: Uuid,
    pub label: Option<String>,
    pub source_id: Uuid,
    pub source_name: String,
    pub destination_id: Uuid,
    pub destination_name: String,
    pub items: Value,
    pub options: Value,
    pub status: String,
    pub progress: Value,
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}
/// A record just looked at, and its status before that.
#[derive(sqlx::FromRow)]
struct Looked {
    #[sqlx(flatten)]
    recorded: Recorded,
    was: String,
}
/// A submission `s` whose transfer Chat has no record of yet, young enough for Globus
/// to know it by its id.
const UNSETTLED: &str = "s.created_at > NOW() - INTERVAL '1 day' AND NOT EXISTS (SELECT 1 FROM globus_transfers t WHERE t.owner_id=s.owner_id AND t.submission_id=s.submission_id)";
const RECORDED: &str = "id,owner_id,connection_id,task_id,label,source_id,source_name,destination_id,destination_name,items,options,status,progress,checked_at,created_at";

impl Recorded {
    /// The card a reply shows for it: what it moves and how it is going.
    pub fn card(&self) -> Value {
        let items = self.items.as_array().cloned().unwrap_or_default();
        let mut transfer = json!({
            "id": self.id,
            "taskId": self.task_id,
            "label": self.label,
            "source": {"id": self.source_id, "name": self.source_name},
            "destination": {"id": self.destination_id, "name": self.destination_name},
            "items": items.iter().take(3).collect::<Vec<_>>(),
            "itemCount": items.len(),
            "options": self.options,
            "created": self.created_at,
            "checkedAt": self.checked_at,
            "link": format!("{ACTIVITY}{}", self.task_id),
        });
        if let (Some(target), Some(progress)) =
            (transfer.as_object_mut(), self.progress.as_object())
        {
            for (key, value) in progress {
                target.insert(key.clone(), value.clone());
            }
        }
        transfer["status"] = json!(self.status);
        json!({"kind": "globus-transfer", "connectionId": self.connection_id, "transfer": transfer})
    }

    fn ended(&self) -> bool {
        matches!(self.status.as_str(), "SUCCEEDED" | "FAILED")
    }
}

/// The wake a wait on a task listens for.
fn wake_key(task: &str) -> String {
    format!("globus-task:{task}")
}

/// Where a call runs: the chat and reply, or the run of an app, that made it, for
/// recording a transfer.
pub struct Place {
    pub conversation: Option<Uuid>,
    /// The run of an app that made it, instead of a chat.
    pub run: Option<Holder>,
    pub message: Option<Uuid>,
    pub call: String,
}

/// The run of an app a transfer is for, and the claim on it of the replica that
/// carries it (apps/lasting.rs).
#[derive(Debug, Clone, Copy)]
pub struct Holder {
    pub run: Uuid,
    pub claim: Uuid,
}

/// One person's Globus, for one turn or one request: their tokens are read when
/// first needed and refreshed when they expire.
pub struct Client {
    connections: Connections,
    app: App,
    user: Uuid,
    tokens: Option<Tokens>,
    /// Collection names seen in this turn, by id, for cards.
    names: HashMap<String, String>,
    /// Tasks looked up before a cancel is put to the person, by id.
    tasks: HashMap<String, Value>,
    /// Tokens for single collections' files used in this turn, kept out of text.
    files: Vec<String>,
    /// What the last call found, as data for a card beside its text.
    card: Option<Value>,
}

/// What came back from one request.
enum Sent {
    Answer(u16, Value, Option<Duration>),
    /// No answer arrived: the request may or may not have reached Globus.
    Lost,
}

impl Client {
    pub fn new(connections: Connections, app: App, user: Uuid) -> Self {
        Self {
            connections,
            app,
            user,
            tokens: None,
            names: HashMap::new(),
            tasks: HashMap::new(),
            files: vec![],
            card: None,
        }
    }

    /// The card of the call just made, if it left one.
    pub fn take_card(&mut self) -> Option<Value> {
        self.card.take()
    }

    /// Text with the person's tokens and the app's secret taken out, in case an
    /// answer ever echoes one.
    pub fn scrub(&self, text: &str) -> String {
        let mut text = text.to_owned();
        let mut secrets: Vec<&str> = vec![self.app.secret()];
        if let Some(tokens) = &self.tokens {
            secrets.extend(tokens.secrets());
        }
        secrets.extend(self.files.iter().map(String::as_str));
        for secret in secrets.into_iter().filter(|s| s.len() >= 8) {
            text = text.replace(secret, "[hidden]");
        }
        text
    }

    /// The access token for the Transfer API: the one in hand while it lasts, else
    /// the saved one, refreshed when it has expired or `force` says Globus refused it.
    async fn token(&mut self, force: bool) -> Result<String, Failure> {
        if let Some(tokens) = self.tokens.as_ref().filter(|t| !force && t.fresh()) {
            return Ok(tokens.access.clone());
        }
        let refused = force
            .then(|| self.tokens.as_ref().map(|t| t.access.clone()))
            .flatten();
        let tokens = self
            .connections
            .globus_tokens(&self.app, self.user, refused.as_deref())
            .await?;
        let access = tokens.access.clone();
        self.tokens = Some(tokens);
        Ok(access)
    }

    async fn send(&self, method: &Method, url: &Url, token: &str, body: Option<&Value>) -> Sent {
        let mut request = self
            .connections
            .clients
            .any
            .request(method.clone(), url.clone())
            .timeout(TIMEOUT)
            .bearer_auth(token)
            .header("accept", "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let Ok(response) = request.send().await else {
            return Sent::Lost;
        };
        let status = response.status().as_u16();
        let after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| Duration::from_secs(s).min(LONGEST_WAIT));
        match crate::http::read_capped(response, MAX_BODY).await {
            Ok(bytes) => Sent::Answer(
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                after,
            ),
            Err(_) => Sent::Lost,
        }
    }

    /// Calls the Transfer API as the person. A request lost in transit, or that found
    /// Globus briefly unavailable, is sent again; one over the rate limit waits,
    /// longer each time; a token Globus refuses is refreshed once.
    async fn api(
        &mut self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, Failure> {
        let mut url = self
            .connections
            .globus
            .transfer
            .join(path)
            .map_err(|_| Failure::Refused("That is not a path Globus takes".into()))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        let (mut refreshed, mut throttled, mut resent) = (false, 0, 0);
        loop {
            let token = self.token(false).await?;
            match self.send(&method, &url, &token, body).await {
                Sent::Answer(status, value, _) if (200..300).contains(&status) => return Ok(value),
                Sent::Answer(401, _, _) if !refreshed => {
                    refreshed = true;
                    self.token(true).await?;
                }
                Sent::Answer(429, _, after) => {
                    if throttled == BACKOFF.len() {
                        return Err(Failure::Unavailable(
                            "Globus is limiting how often Chat may ask for this person. Try again in a minute.".into(),
                        ));
                    }
                    tokio::time::sleep(after.unwrap_or(BACKOFF[throttled])).await;
                    throttled += 1;
                }
                Sent::Answer(502..=504, _, _) | Sent::Lost if resent < RESENT => {
                    tokio::time::sleep(BACKOFF[resent]).await;
                    resent += 1;
                }
                Sent::Answer(status @ 502..=504, value, _) => {
                    return Err(match refused(status, &value) {
                        Failure::Refused(text) => Failure::Unavailable(text),
                        other => other,
                    })
                }
                Sent::Lost => {
                    return Err(Failure::Unavailable(
                        "Globus did not answer. Try again shortly.".into(),
                    ))
                }
                Sent::Answer(status, value, _) => return Err(refused(status, &value)),
            }
        }
    }

    /// Looks up what the person is about to be asked to allow: the collections'
    /// names for a transfer, the task for a cancel. A lookup that fails leaves ids.
    pub async fn prepare(&mut self, tool: &str, args: &Value) {
        match tool {
            "transfer" | "write" | "make_folder" => {
                for key in [
                    "source_collection",
                    "destination_collection",
                    "collection_id",
                ] {
                    if let Ok(id) = id(args, key, "a collection") {
                        self.collection_name(&id).await;
                    }
                }
            }
            "cancel" => {
                if let Ok(task) = id(args, "task_id", "a transfer") {
                    if let Ok(found) = self
                        .api(Method::GET, &format!("task/{task}"), &[], None)
                        .await
                    {
                        self.tasks.insert(task, found);
                    }
                }
            }
            _ => {}
        }
    }

    /// A collection's display name, looked up once.
    async fn collection_name(&mut self, id: &str) -> Option<String> {
        if let Some(name) = self.names.get(id) {
            return Some(name.clone());
        }
        let found = self
            .api(Method::GET, &format!("endpoint/{id}"), &[], None)
            .await
            .ok()?;
        let name = line(&found["display_name"], 256);
        let name = if name.is_empty() {
            line(&found["canonical_name"], 256)
        } else {
            name
        };
        (!name.is_empty()).then(|| {
            self.names.insert(id.to_owned(), name.clone());
            name
        })
    }

    /// Runs one tool. The text is for the model; a card, when the call leaves one,
    /// is taken with `take_card`. A call Globus turned down is not ok, and says why.
    pub async fn call(&mut self, tool: &str, args: &Value, place: &Place) -> (bool, String) {
        self.card = None;
        let result = match tool {
            "collections" => self.collections(args).await,
            "list" => self.list(args).await,
            "read" => self.read(args).await,
            "write" => self.write(args).await,
            "make_folder" => self.make_folder(args).await,
            "transfer" => self.transfer(args, place).await,
            "status" => self.status(args).await,
            "transfers" => self.transfers(args).await,
            "wait" => self.wait(args).await,
            "cancel" => self.cancel(args).await,
            other => Err(Failure::Refused(format!(
                "There is no Globus tool named {other}"
            ))),
        };
        let (ok, text) = match result {
            Ok(text) => (true, text),
            Err(failure) => (false, self.explain(failure, args)),
        };
        (ok, self.scrub(&text))
    }

    /// What a failure means for the model, with a card when the person can fix it.
    fn explain(&mut self, failure: Failure, args: &Value) -> String {
        let collections = |scopes: &[String], names: &HashMap<String, String>| -> Vec<Value> {
            let mut ids = scoped_collections(scopes);
            if ids.is_empty() {
                for key in [
                    "collection_id",
                    "source_collection",
                    "destination_collection",
                ] {
                    if let Ok(id) = id(args, key, "a collection") {
                        if !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                }
            }
            ids.iter()
                .map(|id| json!({"id": id, "name": names.get(id)}))
                .collect()
        };
        let card = |reason: &str,
                    scopes: &[String],
                    parameters: Value,
                    message: &str,
                    collections: Vec<Value>| {
            json!({"kind":"globus-consent","reason":reason,"scopes":scopes,"parameters":parameters,"message":message,"collections":collections})
        };
        match failure {
            Failure::NotConnected => format!(
                "The person has not connected their Globus account. They connect it under {PAGE}."
            ),
            Failure::Reconnect => {
                self.card = Some(card("reconnect", &[], json!({}), "", vec![]));
                format!("The person's Globus sign-in has ended: it was revoked, or not used for six months. A button to connect again is shown in the chat (or they can use {PAGE}); once they have, try again.")
            }
            Failure::Consent { scopes, message } => {
                let found = collections(&scopes, &self.names);
                let named: Vec<String> = found
                    .iter()
                    .map(|c| {
                        c["name"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| c["id"].as_str().unwrap_or("").to_owned())
                    })
                    .collect();
                self.card = Some(card("consent", &scopes, json!({}), &message, found));
                format!(
                    "Globus needs the person's consent before Chat can reach {} for them. A button to give it is shown in the chat. End your reply by saying so; once they have given it, try again.",
                    if named.is_empty() { "this collection".to_owned() } else { named.join(" and ") }
                )
            }
            Failure::Authorization {
                parameters,
                scopes,
                message,
            } => {
                let found = collections(&scopes, &self.names);
                let identity = parameters.contains_key("session_required_identities")
                    || parameters.contains_key("session_required_single_domain");
                self.card = Some(card(
                    "authorization",
                    &scopes,
                    Value::Object(parameters),
                    &message,
                    found,
                ));
                format!(
                    "Globus needs the person to sign in again{} before Chat can use this collection{}. A button is shown in the chat. End your reply by saying so; once they are back, try again.",
                    if identity { " with a particular identity" } else { "" },
                    if message.is_empty() { String::new() } else { format!(" (Globus says: {message})") }
                )
            }
            Failure::Refused(text) | Failure::Unavailable(text) => text,
        }
    }

    async fn collections(&mut self, args: &Value) -> Result<String, Failure> {
        let query = args["query"].as_str().unwrap_or("").trim().to_owned();
        let scope = args["scope"].as_str().unwrap_or("all");
        let said = match scope {
            "mine" => "you manage",
            "recent" => "you used recently",
            "shared" => "shared with you",
            _ => "you can see",
        };
        if said == "you can see" && query.is_empty() {
            return Err(Failure::Refused(
                "Say what to look for: searching all collections needs a query. Or use scope mine, recent or shared.".into(),
            ));
        }
        let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50);
        let (found, hidden) = self.find(&query, scope, limit).await?;
        let mut lines = vec![];
        for c in &found {
            let text = |key: &str| c[key].as_str().unwrap_or("").to_owned();
            let mut facts = vec![text("kind")];
            if !text("owner").is_empty() {
                facts.push(format!("owner {}", text("owner")));
            }
            if !text("organization").is_empty() {
                facts.push(text("organization"));
            }
            if c["highAssurance"] == true {
                facts.push("high assurance: may ask for a recent sign-in".into());
            }
            let description = text("description");
            lines.push(format!(
                "- {} (id {}): {}{}",
                text("name"),
                text("id"),
                facts.join(", "),
                if description.is_empty() {
                    String::new()
                } else {
                    format!(". {description}")
                }
            ));
        }
        let mut text = if lines.is_empty() {
            format!(
                "No collections {said}{}.",
                if query.is_empty() {
                    String::new()
                } else {
                    format!(" match “{}”", clean(&query, 200))
                }
            )
        } else {
            format!(
                "Collections {said}{} (name, id, kind):\n{}",
                if query.is_empty() {
                    String::new()
                } else {
                    format!(" matching “{}”", clean(&query, 200))
                },
                lines.join("\n")
            )
        };
        if hidden > 0 {
            text.push_str(&format!(
                "\n({hidden} more cannot hold data, such as endpoints themselves, and are left out.)"
            ));
        }
        Ok(text)
    }

    async fn transfer(&mut self, args: &Value, place: &Place) -> Result<String, Failure> {
        let plan = plan(args).map_err(Failure::Refused)?;
        let pool = self.connections.pool.clone();
        // The same transfer asked for again after Globus's answer was lost goes under
        // the earlier submission id: Globus then answers with the task it has, if it
        // took it, rather than starting a second one. A chat asks again with a new
        // call, so there it is the same document; in a run it is the same step.
        let earlier: Result<Option<(Uuid, Value)>, _> = match place.run {
            Some(holder) => sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT submission_id, document FROM globus_submissions s WHERE app_run_id=$1 AND call_id=$2 AND {UNSETTLED} \
                 ORDER BY created_at DESC LIMIT 1"
            )))
            .bind(holder.run)
            .bind(&place.call)
            .fetch_optional(&pool)
            .await,
            None => sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT submission_id, document FROM globus_submissions s \
                 WHERE owner_id=$1 AND connection_id=$2 AND app_run_id IS NULL AND {UNSETTLED} \
                   AND document - 'submission_id' = $3::jsonb - 'submission_id' \
                 ORDER BY created_at DESC LIMIT 1"
            )))
            .bind(self.user)
            .bind(self.app.connection)
            .bind(plan.document(""))
            .fetch_optional(&pool)
            .await,
        };
        let earlier = earlier.map_err(|_| Failure::Unavailable(UNRECORDED.into()))?;
        let again = earlier.is_some();
        let (submission, document) = match earlier {
            Some(earlier) => earlier,
            None => {
                let submission = self.api(Method::GET, "submission_id", &[], None).await?;
                let submission = submission["value"]
                    .as_str()
                    .and_then(|v| Uuid::parse_str(v).ok())
                    .ok_or_else(|| {
                        Failure::Unavailable("Globus did not give a submission id".into())
                    })?;
                let document = plan.document(&submission.to_string());
                self.save_submission(submission, &document, place).await?;
                (submission, document)
            }
        };
        let (task, started) = self.submit(submission, &document, again).await?;
        let recorded = self.keep_transfer(&plan, place, submission, task).await;
        // Its first look, for the card; the card follows it from here.
        let mut state = String::new();
        if let Ok(found) = self
            .api(Method::GET, &format!("task/{task}"), &[], None)
            .await
        {
            state = format!(" It is {} now.", state_words(&found));
            let _ = self.record(&found).await;
        }
        if let Some(recorded) = self.recorded(&task.to_string()).await.or(recorded.ok()) {
            self.card = Some(recorded.card());
        }
        let message = line(&started["message"], 300);
        Ok(format!(
            "Started transfer {task}{} from {} to {}: {} item{}.{state}{} Globus runs up to three of the person's transfers at a time and queues the rest. Follow it with status or wait; the card in the chat follows it too.",
            plan.label.as_deref().map(|l| format!(" “{l}”")).unwrap_or_default(),
            named(&self.names, &plan.source),
            named(&self.names, &plan.destination),
            plan.items.len(),
            if plan.items.len() == 1 { "" } else { "s" },
            if message.is_empty() { String::new() } else { format!(" Globus says: {message}") },
        ))
    }

    /// Saves a transfer before it is sent, so one Globus takes is never one Chat has
    /// no record of. For a run only while it is still this replica's: a stop that has
    /// ended the run then finds every transfer there is to cancel.
    async fn save_submission(
        &self,
        submission: Uuid,
        document: &Value,
        place: &Place,
    ) -> Result<(), Failure> {
        let unrecorded = |_| Failure::Unavailable(UNRECORDED.into());
        let pool = &self.connections.pool;
        let Some(holder) = place.run else {
            sqlx::query("INSERT INTO globus_submissions(submission_id,owner_id,connection_id,document) VALUES($1,$2,$3,$4)")
                .bind(submission)
                .bind(self.user)
                .bind(self.app.connection)
                .bind(document)
                .execute(pool)
                .await
                .map_err(unrecorded)?;
            return Ok(());
        };
        let saved = sqlx::query(
            "INSERT INTO globus_submissions(submission_id,owner_id,connection_id,document,app_run_id,call_id) \
             SELECT $1,$2,$3,$4,r.id,$7 FROM app_runs r WHERE r.id=$5 AND r.claim=$6 AND r.status='running' FOR SHARE",
        )
        .bind(submission)
        .bind(self.user)
        .bind(self.app.connection)
        .bind(document)
        .bind(holder.run)
        .bind(holder.claim)
        .bind(&place.call)
        .execute(pool)
        .await
        .map_err(unrecorded)?;
        if saved.rows_affected() == 0 {
            return Err(Failure::Refused(
                "The run was stopped before the transfer was started".into(),
            ));
        }
        Ok(())
    }

    /// Sends a saved transfer to Globus: its task, and Globus's answer. Sent again with
    /// the same submission id when it fails in transit, or by a later call (`again`), it
    /// is not started twice.
    async fn submit(
        &mut self,
        submission: Uuid,
        document: &Value,
        again: bool,
    ) -> Result<(Uuid, Value), Failure> {
        let pool = self.connections.pool.clone();
        let started = match self
            .api(Method::POST, "transfer", &[], Some(document))
            .await
        {
            Ok(started) => started,
            Err(failure) => {
                // Globus turned it down, so nothing was started under this id. That is not
                // known when it did not answer, now or, when it now only asks for
                // consent, an earlier time: the saved submission then stays for a later
                // try to look up.
                let unknown = match failure {
                    Failure::Refused(_) => false,
                    Failure::Unavailable(_) => true,
                    _ => again,
                };
                if !unknown {
                    let _ = sqlx::query("DELETE FROM globus_submissions WHERE submission_id=$1")
                        .bind(submission)
                        .execute(&pool)
                        .await;
                }
                return Err(failure);
            }
        };
        let task = started["task_id"]
            .as_str()
            .and_then(|t| Uuid::parse_str(t).ok())
            .ok_or_else(|| {
                Failure::Unavailable("Globus did not give the transfer's task id".into())
            })?;
        if let Err(error) =
            sqlx::query("UPDATE globus_submissions SET task_id=$2 WHERE submission_id=$1")
                .bind(submission)
                .bind(task)
                .execute(&pool)
                .await
        {
            tracing::warn!(task = %task, "could not record a Globus transfer's task: {error}");
        }
        Ok((task, started))
    }

    /// Records a transfer Globus has taken, for its card.
    async fn keep_transfer(
        &mut self,
        plan: &Plan,
        place: &Place,
        submission: Uuid,
        task: Uuid,
    ) -> Result<Recorded, sqlx::Error> {
        let source = self.collection_name(&plan.source).await;
        let destination = self.collection_name(&plan.destination).await;
        let options = json!({"sync": plan.sync, "verify": plan.verify, "notes": plan.notes()});
        // A run finds its transfer by the step's name, so that name stays.
        let recorded: Result<Recorded, sqlx::Error> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "INSERT INTO globus_transfers(id,owner_id,connection_id,conversation_id,message_id,call_id,task_id,submission_id,label,source_id,source_name,destination_id,destination_name,items,options,app_run_id) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) \
             ON CONFLICT (owner_id,task_id) DO UPDATE \
             SET call_id=CASE WHEN globus_transfers.app_run_id IS NULL THEN EXCLUDED.call_id ELSE globus_transfers.call_id END \
             RETURNING {RECORDED}"
        )))
        .bind(Uuid::new_v4())
        .bind(self.user)
        .bind(self.app.connection)
        .bind(place.conversation)
        .bind(place.message)
        .bind(output::head(&place.call, 128))
        .bind(task)
        .bind(submission)
        .bind(&plan.label)
        .bind(Uuid::parse_str(&plan.source).unwrap_or_default())
        .bind(source.as_deref().unwrap_or(&plan.source))
        .bind(Uuid::parse_str(&plan.destination).unwrap_or_default())
        .bind(destination.as_deref().unwrap_or(&plan.destination))
        .bind(plan.items_json())
        .bind(&options)
        .bind(place.run.map(|holder| holder.run))
        .fetch_one(&self.connections.pool)
        .await;
        if let Err(error) = &recorded {
            tracing::warn!(task = %task, "could not record a Globus transfer: {error}");
        }
        recorded
    }

    /// The person's record of a task, when a chat of theirs started it.
    async fn recorded(&self, task: &str) -> Option<Recorded> {
        let task = Uuid::parse_str(task).ok()?;
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {RECORDED} FROM globus_transfers WHERE owner_id=$1 AND task_id=$2"
        )))
        .bind(self.user)
        .bind(task)
        .fetch_optional(&self.connections.pool)
        .await
        .ok()
        .flatten()
    }

    /// Keeps what Globus says of a task with the person's record of it, when there is
    /// one, and wakes waits on it when that is news: it has ended, or waits for the
    /// person. A look that finds the same again wakes nobody, itself least of all.
    async fn record(&self, task: &Value) -> Option<Recorded> {
        let id = Uuid::parse_str(task["task_id"].as_str()?).ok()?;
        let progress = progress(task);
        let found: Option<(Recorded, String)> = sqlx::query_as::<_, Looked>(sqlx::AssertSqlSafe(format!(
            "UPDATE globus_transfers SET status=$3, progress=$4, checked_at=NOW() \
             FROM (SELECT id AS was_id, status AS was FROM globus_transfers WHERE owner_id=$1 AND task_id=$2 FOR UPDATE) before \
             WHERE id=was_id RETURNING {RECORDED}, was"
        )))
        .bind(self.user)
        .bind(id)
        .bind(progress["status"].as_str().unwrap_or("ACTIVE"))
        .bind(&progress)
        .fetch_optional(&self.connections.pool)
        .await
        .ok()
        .flatten()
        .map(|looked| (looked.recorded, looked.was));
        let news = found
            .as_ref()
            .is_none_or(|(recorded, was)| recorded.status != *was);
        if news && (ended(task) || task["status"] == "INACTIVE") {
            self.connections
                .wakeups
                .send(&self.connections.pool, &wake_key(&id.to_string()))
                .await;
        }
        found.map(|(recorded, _)| recorded)
    }

    /// A task and its latest errors, kept with the record, with the card when a
    /// chat started it.
    async fn look(&mut self, task: &str) -> Result<(Value, Vec<String>), Failure> {
        let found = self
            .api(Method::GET, &format!("task/{task}"), &[], None)
            .await?;
        let troubled = found["faults"].as_f64().unwrap_or(0.0) > 0.0
            || found["status"] != "ACTIVE"
            || found["nice_status"].as_str().is_some_and(|n| {
                !n.is_empty() && !n.eq_ignore_ascii_case("ok") && !n.eq_ignore_ascii_case("queued")
            });
        let mut errors = vec![];
        if troubled && found["status"] != "SUCCEEDED" {
            let pairs = [
                ("filter", "is_error:1".to_owned()),
                ("limit", "5".to_owned()),
            ];
            if let Ok(events) = self
                .api(
                    Method::GET,
                    &format!("task/{task}/event_list"),
                    &pairs,
                    None,
                )
                .await
            {
                for e in events["DATA"].as_array().into_iter().flatten().take(5) {
                    errors.push(format!(
                        "- {} {}: {}{}",
                        line(&e["time"], 40),
                        line(&e["code"], 80),
                        line(&e["description"], 200),
                        match line(&e["details"], 300) {
                            d if d.is_empty() => String::new(),
                            d => format!(" ({d})"),
                        }
                    ));
                }
            }
        }
        if let Some(recorded) = self.record(&found).await {
            self.card = Some(recorded.card());
        }
        Ok((found, errors))
    }

    async fn status(&mut self, args: &Value) -> Result<String, Failure> {
        let task = id(args, "task_id", "a transfer")?;
        let (found, errors) = self.look(&task).await?;
        Ok(task_text(&found, &errors))
    }

    async fn transfers(&mut self, args: &Value) -> Result<String, Failure> {
        let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 25);
        let mut filter = "type:TRANSFER".to_owned();
        if let Some(state) = args["state"]
            .as_str()
            .filter(|s| ["ACTIVE", "INACTIVE", "SUCCEEDED", "FAILED"].contains(s))
        {
            filter.push_str(&format!("/status:{state}"));
        }
        let found = self
            .api(
                Method::GET,
                "task_list",
                &[("limit", limit.to_string()), ("filter", filter)],
                None,
            )
            .await?;
        let mut tasks: Vec<&Value> = found["DATA"].as_array().into_iter().flatten().collect();
        tasks.sort_by(|a, b| b["request_time"].as_str().cmp(&a["request_time"].as_str()));
        if tasks.is_empty() {
            return Ok("No transfers of yours.".into());
        }
        let lines: Vec<String> = tasks
            .iter()
            .map(|t| {
                let label = line(&t["label"], 128);
                format!(
                    "- {}{}: {}. {} → {}, {} of {} files, {}, requested {}",
                    line(&t["task_id"], 40),
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!(" “{label}”")
                    },
                    state_words(t),
                    line(&t["source_endpoint_display_name"], 256),
                    line(&t["destination_endpoint_display_name"], 256),
                    t["files_transferred"].as_f64().unwrap_or(0.0),
                    t["files"].as_f64().unwrap_or(0.0),
                    size(t["bytes_transferred"].as_f64().unwrap_or(0.0)),
                    line(&t["request_time"], 40)
                )
            })
            .collect();
        Ok(format!(
            "Your latest transfers, newest first:\n{}",
            lines.join("\n")
        ))
    }

    /// Waits for a task to end or stop for the person, checking Globus gently: after
    /// five seconds, then less often up to a minute. A cancel, or a card that finds
    /// the task ended, wakes it at once.
    async fn wait(&mut self, args: &Value) -> Result<String, Failure> {
        let task = id(args, "task_id", "a transfer")?;
        let seconds = args["seconds"]
            .as_u64()
            .unwrap_or(WAIT_DEFAULT)
            .clamp(10, WAIT_MAX);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        let mut pause = WAIT_FIRST;
        loop {
            let (found, errors) = self.look(&task).await?;
            if ended(&found) || found["status"] == "INACTIVE" {
                return Ok(task_text(&found, &errors));
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(format!(
                    "Still going after {seconds} s.\n{}\nCall wait again, or end your reply: the card in the chat keeps following it.",
                    task_text(&found, &errors)
                ));
            }
            self.connections
                .wakeups
                .wait(&wake_key(&task), pause.min(deadline - now))
                .await;
            pause = (pause * 2).min(WAIT_LONGEST);
        }
    }

    async fn cancel(&mut self, args: &Value) -> Result<String, Failure> {
        let task = id(args, "task_id", "a transfer")?;
        let answer = self
            .api(Method::POST, &format!("task/{task}/cancel"), &[], None)
            .await?;
        let message = line(&answer["message"], 300);
        let code = line(&answer["code"], 80);
        let mut text = format!(
            "Asked Globus to cancel transfer {task}. Globus says: {}",
            if message.is_empty() { code } else { message }
        );
        if let Ok((found, _)) = self.look(&task).await {
            text.push_str(&format!("\nIt is {} now.", state_words(&found)));
        }
        self.connections
            .wakeups
            .send(&self.connections.pool, &wake_key(&task))
            .await;
        Ok(text)
    }
}

/// What a transfer's card says once the administrator has removed Globus.
pub const NOT_SET_UP: &str = "Globus is no longer set up on this server";

/// The live card of one of the person's transfers: what Chat last read, or what
/// Globus says now when that is more than a few seconds old and the task goes on.
pub async fn transfer_card(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let connections = s
        .connections
        .clone()
        .ok_or_else(|| ApiError::feature_off("Connections are not configured"))?;
    let recorded: Option<Recorded> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RECORDED} FROM globus_transfers WHERE id=$1 AND owner_id=$2"
    )))
    .bind(id)
    .bind(user.id)
    .fetch_optional(&connections.pool)
    .await?;
    // Removing the app takes the records of transfers with it: the card hears why.
    let Some(recorded) = recorded else {
        if connections.globus_app().await?.is_none() {
            return Err(ApiError::feature_off(NOT_SET_UP));
        }
        return Err(ApiError::not_found());
    };
    let fresh = recorded
        .checked_at
        .is_some_and(|at| (chrono::Utc::now() - at).to_std().unwrap_or_default() < CARD_FRESH);
    if recorded.ended() || fresh {
        return Ok(Json(json!({"card": recorded.card()})));
    }
    let Some(app) = connections.globus_app().await?.filter(|a| a.enabled) else {
        return Ok(Json(
            json!({"card": recorded.card(), "error": "Globus is not set up on this server now"}),
        ));
    };
    let mut client = Client::new(connections, app, user.id);
    let task = recorded.task_id.to_string();
    let answer = match client
        .api(Method::GET, &format!("task/{task}"), &[], None)
        .await
    {
        Ok(found) => match client.record(&found).await {
            Some(updated) => json!({"card": updated.card()}),
            None => json!({"card": recorded.card()}),
        },
        Err(failure) => {
            let reconnect = failure == Failure::Reconnect;
            let error = match failure {
                Failure::NotConnected => {
                    format!("Connect your Globus account under {PAGE} to follow it")
                }
                Failure::Reconnect => format!("Connect Globus again under {PAGE} to follow it"),
                Failure::Consent { .. } | Failure::Authorization { .. } => {
                    "Globus needs you to sign in again to show it".to_owned()
                }
                Failure::Refused(text) | Failure::Unavailable(text) => text,
            };
            json!({"card": recorded.card(), "error": client.scrub(&error), "reconnect": reconnect})
        }
    };
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transfer_is_read_once_the_way_the_card_and_the_request_read_it() {
        let args = json!({
            "source_collection": "6C54CADE-BDE5-45C1-BDEA-F4BD71DBA2CC",
            "destination_collection": "31ce9ba0-6e1b-4e9a-9e3a-4c1b1b6d2b3f",
            "items": [
                {"source_path": "/data/run-7/", "destination_path": "/~/run-7/", "recursive": true},
                {"source_path": "/data/notes.txt", "destination_path": "/~/notes.txt"}
            ],
            "label": "Run 7",
            "sync_level": "mtime"
        });
        let read = plan(&args).unwrap();
        assert_eq!(read.source, "6c54cade-bde5-45c1-bdea-f4bd71dba2cc");
        assert_eq!(
            read.items[0],
            Item {
                from: "/data/run-7/".into(),
                to: "/~/run-7/".into(),
                folder: true
            }
        );
        assert!(!read.items[1].folder);
        assert!(
            read.verify,
            "checksums are checked unless the call says not to"
        );
        let document = read.document("sub-1");
        assert_eq!(document["sync_level"], 2);
        assert_eq!(document["verify_checksum"], true);
        assert_eq!(document["submission_id"], "sub-1");
        assert_eq!(document["DATA"][0]["DATA_TYPE"], "transfer_item");
        assert_eq!(document["DATA"][0]["recursive"], true);
        assert_eq!(document["label"], "Run 7");

        for (bad, says) in [
            (json!({"items": []}), "source_collection"),
            (
                json!({"source_collection":"x","destination_collection":"y","items":[{"source_path":"a","destination_path":"b"}]}),
                "source_collection",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[]}),
                "at least one",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a","destination_path":"b","recursive":"true"}]}),
                "true or false",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a\nb","destination_path":"b"}]}),
                "one line",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a","destination_path":"b","overwrite":false}]}),
                "no field named",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a","destination_path":"b"}],"label":"two\nlines"}),
                "label",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a","destination_path":"b"}],"sync_level":3}),
                "sync_level",
            ),
            (
                json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":[{"source_path":"a","destination_path":"b"}],"verify_checksum":"no"}),
                "verify_checksum",
            ),
        ] {
            let refused = plan(&bad).unwrap_err();
            assert!(refused.contains(says), "{bad}: {refused}");
        }
        let many: Vec<Value> = (0..=MAX_ITEMS)
            .map(|i| json!({"source_path":format!("/{i}"),"destination_path":format!("/{i}")}))
            .collect();
        let refused = plan(&json!({"source_collection":args["source_collection"],"destination_collection":args["destination_collection"],"items":many})).unwrap_err();
        assert!(refused.contains("at most 100"), "{refused}");
    }

    #[test]
    fn what_globus_needs_is_read_from_either_shape_of_its_error() {
        let scope = "urn:globus:auth:scope:transfer.api.globus.org:all[*https://auth.globus.org/scopes/6c54cade-bde5-45c1-bdea-f4bd71dba2cc/data_access]";
        // The Transfer API's own error.
        let top = json!({"code":"ConsentRequired","message":"Missing required data_access consent","required_scopes":[scope]});
        assert_eq!(
            need(&top),
            Some(Failure::Consent {
                scopes: vec![scope.into()],
                message: "Missing required data_access consent".into()
            })
        );
        // Globus's general error format.
        let general = json!({"errors":[{"code":"ConsentRequired","authorization_parameters":{"required_scopes":[scope]}}]});
        assert!(
            matches!(need(&general), Some(Failure::Consent { scopes, .. }) if scopes == vec![scope.to_owned()])
        );
        assert_eq!(
            scoped_collections(&[scope.to_owned()]),
            vec!["6c54cade-bde5-45c1-bdea-f4bd71dba2cc".to_owned()]
        );
        // A sign-in with a particular identity.
        let high = json!({"code":"AuthorizationRequired","message":"Session reauthentication required","authorization_parameters":{"session_message":"Sign in with your university","session_required_identities":["8f3c1d0a-0000-4000-8000-000000000001"],"session_required_mfa":true}});
        match need(&high) {
            Some(Failure::Authorization {
                parameters,
                message,
                ..
            }) => {
                assert_eq!(parameters["session_required_mfa"], true);
                assert_eq!(message, "Session reauthentication required");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            need(&json!({"code":"PermissionDenied","message":"No"})),
            None
        );
        assert_eq!(
            refused(
                403,
                &json!({"code":"PermissionDenied","message":"You do not have permission\u{7}"})
            ),
            Failure::Refused("Globus: You do not have permission (PermissionDenied)".into())
        );
    }

    #[test]
    fn a_task_reads_in_plain_words() {
        let task = |status: &str, nice: &str| json!({"status":status,"nice_status":nice});
        assert_eq!(state_words(&task("ACTIVE", "OK")), "moving");
        assert!(state_words(&task("ACTIVE", "Queued")).starts_with("queued"));
        assert!(state_words(&task("ACTIVE", "PERMISSION_DENIED")).contains("keeps retrying"));
        assert_eq!(state_words(&task("SUCCEEDED", "")), "finished");
        assert!(state_words(
            &json!({"status":"INACTIVE","nice_status_short_description":"Credentials expired"})
        )
        .ends_with("Credentials expired"));
        assert_eq!(
            state_words(
                &json!({"status":"FAILED","fatal_error":{"code":"CANCELED","description":"canceled"}})
            ),
            "cancelled"
        );
        assert_eq!(
            state_words(
                &json!({"status":"FAILED","fatal_error":{"code":"ENDPOINT_ERROR","description":"Disk full"}})
            ),
            "failed: Disk full"
        );
        assert_eq!(size(812.0), "812 B");
        assert_eq!(size(4_200_000.0), "4.20 MB");
        assert_eq!(size(1_310_000_000_000.0), "1.31 TB");
        let shown = progress(
            &json!({"status":"ACTIVE","files":10,"files_transferred":4,"bytes_transferred":400,"total_estimated_bytes":1000,"effective_bytes_per_second":50,"faults":1,"nice_status":"OK"}),
        );
        assert_eq!(
            (
                shown["files"].as_f64(),
                shown["totalBytes"].as_f64(),
                shown["state"].as_str()
            ),
            (Some(10.0), Some(1000.0), Some("moving"))
        );
    }
}
