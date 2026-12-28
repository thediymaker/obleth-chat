//! What a collection holds, beyond listing it for the model: the folder card a reply
//! leaves, the page's own browsing and transfers started by hand from that card, new
//! folders, and reading and writing one file.
//!
//! One file is read or written over the collection's own HTTPS address, not the
//! Transfer API. That takes the person's consent for that collection, asked for the
//! first time a file on it is opened, and a token that works on that collection only.
//! The address comes from the collection's record at Globus, which its owner writes: it
//! must be an https name, and Chat connects to public addresses only.
use super::{
    clean, id, kind_words, line, path, plan, refused, size, Client, Failure, Place, Recorded,
    LISTED, LISTED_ASKED, MAX_BODY, MAX_PATH, NOT_SET_UP, RECORDED,
};
use crate::connections::Connections;
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use futures_util::StreamExt;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use url::Url;
use uuid::Uuid;

/// How much of a file the model reads at once; it fits a tool's whole answer.
const READ: usize = 40 * 1024;
/// How far into a file Chat skips when the collection sends it from the start anyway.
const SKIP: usize = MAX_BODY;
/// The largest file Chat writes: text a model wrote, not data. Data goes by transfer.
pub(super) const WRITTEN: usize = 1024 * 1024;
const FILE_TIMEOUT: Duration = Duration::from_secs(60);
/// What stays as it is in a path of an address.
const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// The scope for one collection's files over HTTPS.
pub(super) fn https_scope(collection: &str) -> String {
    format!("https://auth.globus.org/scopes/{collection}/https")
}

/// One folder of a collection, as Globus listed it.
pub(super) struct Folder {
    pub collection: String,
    pub name: String,
    /// Absolute when Globus says so, ending in a slash.
    pub path: String,
    entries: Vec<Value>,
    offset: u64,
    /// Entries after the ones shown.
    more: u64,
    /// `more` is a lower bound: Globus did not say how many there are.
    at_least: bool,
    /// A folder in this one named like the person's Globus account.
    home: Option<String>,
}

impl Folder {
    /// The entries on this page of the folder.
    pub(super) fn entries(&self) -> &[Value] {
        &self.entries
    }
    /// Whether the folder has entries after these.
    pub(super) fn goes_on(&self) -> bool {
        // Without a total, a full page of all Globus sends may not be the last.
        self.more > 0 || self.at_least
    }

    /// The card a reply shows, and what the page gets when it opens a folder itself.
    pub fn json(&self) -> Value {
        json!({
            "collection": {"id": self.collection, "name": self.name},
            "path": self.path,
            "entries": self.entries,
            "offset": self.offset,
            "more": self.more,
            "home": self.home,
        })
    }

    fn text(&self) -> String {
        let shown: Vec<String> = self
            .entries
            .iter()
            .map(|e| {
                let name = e["name"].as_str().unwrap_or("");
                let changed = match e["modified"].as_str().unwrap_or("") {
                    "" => String::new(),
                    at => format!(", changed {at}"),
                };
                match e["type"].as_str() {
                    Some("dir") => format!("- {name}/ (folder){changed}"),
                    Some("link") => format!("- {name} (link){changed}"),
                    _ => format!(
                        "- {name}  {}{changed}",
                        size(e["size"].as_f64().unwrap_or(0.0))
                    ),
                }
            })
            .collect();
        let mut text = format!(
            "{} on {}{}:\n{}",
            self.path,
            self.name,
            if self.offset > 0 {
                format!(", from entry {}", self.offset)
            } else {
                String::new()
            },
            if shown.is_empty() {
                "(empty)".to_owned()
            } else {
                shown.join("\n")
            }
        );
        if self.more > 0 {
            text.push_str(&format!(
                "\n…and {}{} more entries not shown. List again with offset {} for the next.",
                if self.at_least { "at least " } else { "" },
                self.more,
                self.offset + shown.len() as u64
            ));
        }
        if let Some(home) = &self.home {
            text.push_str(&format!("\n{home} is named like the person's own account, so it is probably their home folder: when they asked about their own files, list it next."));
        }
        text.push_str(SHOWN);
        text
    }
}

/// What an entry is to the card. A broken link can no more be sent than a working one
/// can be told a file or a folder.
fn kind(of: &Value) -> &'static str {
    match of.as_str().unwrap_or("") {
        "dir" => "dir",
        "link" | "invalid_symlink" => "link",
        _ => "file",
    }
}

/// Said with every listing, so a reply does not type a folder out again.
const SHOWN: &str = "\n\nThe person sees this folder as a card in the chat, where they can open folders, pick files and start transfers. Do not repeat the entries: answer what they asked in a few sentences.";

impl Client {
    /// Who the person is at Globus, up to the @: usually their account name on their
    /// own institution's systems.
    async fn account(&self) -> Option<String> {
        let identity: Option<String> = sqlx::query_scalar(
            "SELECT options->>'identity' FROM connection_credentials WHERE connection_id=$1 AND user_id=$2",
        )
        .bind(self.app.connection)
        .bind(self.user)
        .fetch_optional(&self.connections.pool)
        .await
        .ok()
        .flatten()
        .flatten();
        identity
            .and_then(|i| i.split('@').next().map(str::to_owned))
            .filter(|name| !name.is_empty())
    }

    /// One folder as a card and the model get it.
    pub(super) async fn folder(
        &mut self,
        collection: &str,
        at: Option<&str>,
        hidden: bool,
        offset: u64,
    ) -> Result<Folder, Failure> {
        self.page(collection, at, hidden, offset, LISTED).await
    }

    /// One folder with up to `most` of its entries, of the LISTED_ASKED Globus sends.
    pub(super) async fn page(
        &mut self,
        collection: &str,
        at: Option<&str>,
        hidden: bool,
        offset: u64,
        most: usize,
    ) -> Result<Folder, Failure> {
        let mut pairs = vec![
            ("limit", LISTED_ASKED.to_string()),
            ("offset", offset.to_string()),
            ("orderby", "type ASC, name ASC".to_owned()),
        ];
        if let Some(at) = at.filter(|p| !p.trim().is_empty()) {
            pairs.push(("path", path(&json!(at), "path").map_err(Failure::Refused)?));
        }
        if hidden {
            pairs.push(("show_hidden", "true".into()));
        }
        // Named first, so a card asking for consent says for which collection.
        let name = self
            .collection_name(collection)
            .await
            .unwrap_or_else(|| collection.to_owned());
        let found = self
            .api(
                Method::GET,
                &format!("operation/endpoint/{collection}/ls"),
                &pairs,
                None,
            )
            .await?;
        let all: Vec<&Value> = found["DATA"].as_array().into_iter().flatten().collect();
        let mut path = [&found["absolute_path"], &found["path"]]
            .into_iter()
            .map(|p| line(p, MAX_PATH))
            .find(|p| !p.is_empty())
            .unwrap_or_else(|| "/~/".into());
        if !path.ends_with('/') {
            path.push('/');
        }
        let account = self.account().await;
        let home = account
            .filter(|a| !path.split('/').any(|part| part == a))
            .filter(|a| {
                all.iter()
                    .any(|e| e["type"] == "dir" && e["name"] == a.as_str())
            })
            .map(|a| format!("{path}{a}/"));
        let entries: Vec<Value> = all
            .iter()
            .take(most)
            .map(|e| {
                json!({
                    "name": line(&e["name"], 512),
                    "type": kind(&e["type"]),
                    "size": e["size"].as_u64().unwrap_or(0),
                    "modified": line(&e["last_modified"], 40).trim_end_matches("+00:00"),
                })
            })
            .collect();
        // How many the folder holds past what is shown: Globus's total when it says,
        // or at least what it sent.
        let total = found["total"]
            .as_u64()
            .map(|t| t.saturating_sub(offset))
            .unwrap_or(all.len() as u64);
        Ok(Folder {
            collection: collection.to_owned(),
            name,
            path,
            more: total.saturating_sub(entries.len() as u64),
            at_least: found["total"].is_null() && all.len() >= LISTED_ASKED,
            entries,
            offset,
            home,
        })
    }

    pub(super) async fn list(&mut self, args: &Value) -> Result<String, Failure> {
        let collection = id(args, "collection_id", "a collection")?;
        let offset = args["offset"].as_u64().unwrap_or(0).min(1_000_000);
        let folder = self
            .folder(
                &collection,
                args["path"].as_str(),
                args["show_hidden"] == true,
                offset,
            )
            .await?;
        self.card = Some(json!({"kind": "globus-folder", "folder": folder.json()}));
        Ok(folder.text())
    }

    /// Collections that match, as data, and how many matched that cannot hold any.
    pub(super) async fn find(
        &mut self,
        query: &str,
        scope: &str,
        limit: u64,
    ) -> Result<(Vec<Value>, usize), Failure> {
        let mut pairs = vec![
            (
                "filter_scope",
                match scope {
                    "mine" => "my-endpoints",
                    "recent" => "recently-used",
                    "shared" => "shared-with-me",
                    _ => "all",
                }
                .to_owned(),
            ),
            ("limit", limit.to_string()),
        ];
        if !query.is_empty() {
            pairs.push(("filter_fulltext", clean(query, 200)));
        }
        let found = self
            .api(Method::GET, "endpoint_search", &pairs, None)
            .await?;
        let (mut shown, mut hidden) = (vec![], 0);
        for c in found["DATA"].as_array().into_iter().flatten() {
            // A collection that cannot hold data, such as an endpoint itself.
            if c["non_functional"] == true {
                hidden += 1;
                continue;
            }
            let id = line(&c["id"], 40);
            let name = [&c["display_name"], &c["canonical_name"]]
                .into_iter()
                .map(|n| line(n, 256))
                .find(|n| !n.is_empty())
                .unwrap_or_default();
            if !id.is_empty() && !name.is_empty() {
                self.names.insert(id.clone(), name.clone());
            }
            shown.push(json!({
                "id": id,
                "name": name,
                "kind": kind_words(c["entity_type"].as_str().unwrap_or("")),
                "owner": line(&c["owner_string"], 120),
                "organization": line(&c["organization"], 120),
                "highAssurance": c["high_assurance"] == true,
                "description": line(&c["description"], 200),
            }));
        }
        Ok((shown, hidden))
    }

    pub(super) async fn make_folder(&mut self, args: &Value) -> Result<String, Failure> {
        let collection = id(args, "collection_id", "a collection")?;
        let at = path(&args["path"], "path").map_err(Failure::Refused)?;
        self.collection_name(&collection).await;
        self.api(
            Method::POST,
            &format!("operation/endpoint/{collection}/mkdir"),
            &[],
            Some(&json!({"DATA_TYPE": "mkdir", "path": at})),
        )
        .await?;
        Ok(format!(
            "Made the folder {at} on {}.",
            self.names.get(&collection).unwrap_or(&collection)
        ))
    }

    /// Where one file is over HTTPS, and the consent its collection takes.
    async fn address(&mut self, collection: &str, at: &str) -> Result<(Url, Vec<String>), Failure> {
        let known = self
            .api(Method::GET, &format!("endpoint/{collection}"), &[], None)
            .await?;
        let name = line(&known["display_name"], 256);
        if !name.is_empty() {
            self.names.insert(collection.to_owned(), name);
        }
        let none = || {
            Failure::Refused("This collection does not offer its files over HTTPS, so Chat cannot open one directly. Listing it and transfers to and from it work.".into())
        };
        let base = known["https_server"]
            .as_str()
            .filter(|b| !b.is_empty())
            .and_then(|b| Url::parse(b).ok())
            .ok_or_else(none)?;
        // Tests stand in for Globus over http on this machine; Globus is always https.
        let stand_in = self.connections.globus.transfer.scheme() == "http";
        let named = matches!(base.host(), Some(url::Host::Domain(_)));
        if !stand_in && (base.scheme() != "https" || !named) {
            return Err(none());
        }
        // A path that is not absolute is under the person's home, which only the
        // Transfer API resolves.
        let at = if at.starts_with('/') && !at.starts_with("/~") {
            at.to_owned()
        } else {
            let (parent, file) = at.rsplit_once('/').unwrap_or(("~", at));
            let folder = self
                .api(
                    Method::GET,
                    &format!("operation/endpoint/{collection}/ls"),
                    &[("path", format!("{parent}/")), ("limit", "1".into())],
                    None,
                )
                .await?;
            let absolute = line(&folder["absolute_path"], MAX_PATH);
            if absolute.is_empty() {
                format!("/{}/{file}", parent.trim_matches('/'))
            } else {
                format!("{}/{file}", absolute.trim_end_matches('/'))
            }
        };
        if at.ends_with('/') || at.split('/').any(|part| part == "." || part == "..") {
            return Err(Failure::Refused(
                "path must name one file, without . or .. in it".into(),
            ));
        }
        let mut url = base;
        url.set_query(None);
        url.set_fragment(None);
        url.set_path(&utf8_percent_encode(&at, PATH).to_string());
        let mut scopes = vec![https_scope(collection)];
        if known["entity_type"] == "GCSv5_mapped_collection" && known["high_assurance"] != true {
            scopes.push(format!(
                "https://auth.globus.org/scopes/{collection}/data_access"
            ));
        }
        Ok((url, scopes))
    }

    /// One request for a file, as the person. A token the collection refuses is
    /// renewed once; without one, the person is asked for consent.
    async fn file(
        &mut self,
        collection: &str,
        scopes: &[String],
        method: Method,
        url: &Url,
        range: Option<String>,
        body: Option<&str>,
    ) -> Result<reqwest::Response, Failure> {
        let clients = &self.connections.clients;
        let client = if self.connections.globus.transfer.scheme() == "http" {
            clients.any.clone()
        } else {
            clients.public.clone()
        };
        let mut refused_token: Option<String> = None;
        loop {
            let token = self
                .connections
                .globus_file_token(&self.app, self.user, collection, refused_token.as_deref())
                .await?
                .ok_or_else(|| Failure::Consent {
                    scopes: scopes.to_vec(),
                    message: String::new(),
                })?;
            if !self.files.contains(&token) {
                self.files.push(token.clone());
            }
            let mut request = client
                .request(method.clone(), url.clone())
                .timeout(FILE_TIMEOUT)
                .bearer_auth(&token)
                .header("accept-encoding", "identity");
            if let Some(range) = &range {
                request = request.header("range", range);
            }
            if let Some(body) = body {
                request = request
                    .header("content-type", "application/octet-stream")
                    .body(body.to_owned());
            }
            let response = request.send().await.map_err(|_| {
                Failure::Unavailable(if method == Method::PUT {
                    "The collection did not answer, so whether it took the file is not known. List the folder before trying again.".into()
                } else {
                    "The collection's server did not answer. Try again shortly.".into()
                })
            })?;
            if response.status() == StatusCode::UNAUTHORIZED {
                if refused_token.is_none() {
                    refused_token = Some(token);
                    continue;
                }
                return Err(Failure::Consent {
                    scopes: scopes.to_vec(),
                    message: String::new(),
                });
            }
            return Ok(response);
        }
    }

    /// What a file request that did not work means.
    async fn file_refused(&self, response: reqwest::Response, at: &str) -> Failure {
        let status = response.status().as_u16();
        let body = crate::http::read_capped(response, 64 * 1024)
            .await
            .unwrap_or_default();
        let answer: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if let Some(need) = super::need(&answer) {
            return need;
        }
        match status {
            404 => Failure::Refused(format!("There is no file {at} on this collection")),
            403 => Failure::Refused(format!(
                "The collection does not let this person do that with {at}"
            )),
            405 => Failure::Refused("This collection does not allow that over HTTPS".into()),
            413 => Failure::Refused("The collection does not take a file this large".into()),
            _ if answer.is_object() => refused(status, &answer),
            _ => Failure::Refused(format!("The collection answered HTTP {status}")),
        }
    }

    pub(super) async fn read(&mut self, args: &Value) -> Result<String, Failure> {
        let collection = id(args, "collection_id", "a collection")?;
        let at = path(&args["path"], "path").map_err(Failure::Refused)?;
        let (url, scopes) = self.address(&collection, &at).await?;
        let head = self
            .file(&collection, &scopes, Method::HEAD, &url, None, None)
            .await?;
        if !head.status().is_success() {
            return Err(self.file_refused(head, &at).await);
        }
        let total: Option<usize> = head
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        if total == Some(0) {
            return Ok(format!("{at} is empty."));
        }
        let start = match (args["from_end"] == true, total) {
            (true, Some(total)) => total.saturating_sub(READ),
            (true, None) => {
                return Err(Failure::Refused(
                    "The collection does not say how large the file is, so its end cannot be read. Read it from the start.".into(),
                ))
            }
            _ => usize::try_from(args["offset"].as_u64().unwrap_or(0)).unwrap_or(usize::MAX),
        };
        if total.is_some_and(|total| start >= total) {
            return Err(Failure::Refused(format!(
                "offset is past the end of the file, which is {} bytes",
                total.unwrap_or(0)
            )));
        }
        let range = format!("bytes={start}-{}", start.saturating_add(READ - 1));
        let answer = self
            .file(&collection, &scopes, Method::GET, &url, Some(range), None)
            .await?;
        // A collection that does not take a range sends the file from its start.
        let skip = match answer.status().as_u16() {
            206 => 0,
            200 if start <= SKIP => start,
            200 => {
                return Err(Failure::Refused(format!(
                    "This collection sends files only from the start, and Chat reads the first {} of one that way. Transfer it to where it can be worked on.",
                    size(SKIP as f64)
                )))
            }
            _ => return Err(self.file_refused(answer, &at).await),
        };
        let part = window(answer, skip, READ).await?;
        let (cut, text) = text(&part, start > 0).ok_or_else(|| {
            Failure::Refused(format!(
                "{at} is not a text file{}. Transfer it to where it can be worked on.",
                total
                    .map(|t| format!(" ({})", size(t as f64)))
                    .unwrap_or_default()
            ))
        })?;
        // The next part starts with the character this one leaves out at its end. At the
        // end of the file nothing follows, so there is nothing to read on for.
        let end = match total {
            Some(total) if start + part.len() >= total => total,
            _ => start + cut + text.len(),
        };
        let whole = start == 0 && total.is_some_and(|t| end >= t);
        Ok(format!(
            "{at} on {}{}:\n{text}",
            self.names.get(&collection).unwrap_or(&collection),
            match total {
                Some(total) if whole => format!(", {}", size(total as f64)),
                Some(total) => format!(
                    ", bytes {start} to {end} of {total}{}",
                    if end < total {
                        format!(" (read on with offset {end})")
                    } else {
                        String::new()
                    }
                ),
                None => format!(", from byte {start}"),
            }
        ))
    }

    /// A whole text file of up to what Chat writes, for an app's step.
    pub(super) async fn whole(&mut self, collection: &str, at: &str) -> Result<String, Failure> {
        let (url, scopes) = self.address(collection, at).await?;
        let answer = self
            .file(collection, &scopes, Method::GET, &url, None, None)
            .await?;
        if !answer.status().is_success() {
            return Err(self.file_refused(answer, at).await);
        }
        let large = answer
            .content_length()
            .is_some_and(|length| length > WRITTEN as u64);
        // One byte more than fits tells a file that is too large from one that just fits.
        let bytes = if large {
            vec![0; WRITTEN + 1]
        } else {
            window(answer, 0, WRITTEN + 1).await?
        };
        if bytes.len() > WRITTEN {
            return Err(Failure::Refused(format!(
                "{at} is larger than {}, the most a step reads. Copy it to where a job can work on it",
                size(WRITTEN as f64)
            )));
        }
        String::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or_else(|| Failure::Refused(format!("{at} is not a text file")))
    }

    pub(super) async fn write(&mut self, args: &Value) -> Result<String, Failure> {
        let collection = id(args, "collection_id", "a collection")?;
        let (at, content, replace) = written(args).map_err(Failure::Refused)?;
        let (url, scopes) = self.address(&collection, &at).await?;
        let there = self
            .file(&collection, &scopes, Method::HEAD, &url, None, None)
            .await?;
        let exists = match there.status().as_u16() {
            200..=299 => true,
            404 => false,
            _ => return Err(self.file_refused(there, &at).await),
        };
        if exists && !replace {
            return Err(Failure::Refused(format!(
                "{at} is already there, and nothing was written. Choose another name, or set overwrite to replace it."
            )));
        }
        let answer = self
            .file(
                &collection,
                &scopes,
                Method::PUT,
                &url,
                None,
                Some(&content),
            )
            .await?;
        if !answer.status().is_success() {
            return Err(self.file_refused(answer, &at).await);
        }
        Ok(format!(
            "{} {at} on {}: {}.",
            if exists { "Replaced" } else { "Wrote" },
            self.names.get(&collection).unwrap_or(&collection),
            size(content.len() as f64)
        ))
    }
}

/// Reads a write's arguments the one way the Allow card, and the request, read them.
pub(super) fn written(args: &Value) -> Result<(String, String, bool), String> {
    let at = path(&args["path"], "path")?;
    if at.ends_with('/') {
        return Err("path must name a file, not a folder".into());
    }
    let content = args["content"].as_str().ok_or("content must be text")?;
    if content.len() > WRITTEN {
        return Err(format!(
            "content is at most {}; larger files go by transfer",
            size(WRITTEN as f64)
        ));
    }
    let replace = match &args["overwrite"] {
        Value::Bool(replace) => *replace,
        Value::Null => false,
        _ => return Err("overwrite must be true or false, without quotes".into()),
    };
    Ok((at, content.to_owned(), replace))
}

/// `take` bytes of an answer after its first `skip`, without holding the rest.
async fn window(
    response: reqwest::Response,
    mut skip: usize,
    take: usize,
) -> Result<Vec<u8>, Failure> {
    let mut kept = vec![];
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|_| Failure::Unavailable("The file stopped arriving. Try again.".into()))?;
        let from = skip.min(chunk.len());
        skip -= from;
        let room = take - kept.len();
        kept.extend_from_slice(&chunk[from..][..room.min(chunk.len() - from)]);
        if kept.len() == take {
            break;
        }
    }
    Ok(kept)
}

/// A part of a file as text, or nothing when it is not text. A character cut at either
/// end of the part is left out; the bytes left out at its start are counted.
fn text(part: &[u8], middle: bool) -> Option<(usize, String)> {
    let mut start = 0;
    if middle {
        while start < part.len().min(4) && part[start] & 0b1100_0000 == 0b1000_0000 {
            start += 1;
        }
    }
    let part = &part[start..];
    let text = match std::str::from_utf8(part) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&part[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    (!text.contains('\0')).then(|| (start, text.to_owned()))
}

/// The person's Globus, for a request of the page itself.
async fn client(s: &AppState, headers: &HeaderMap, change: bool) -> Result<Client, ApiError> {
    let user = s.auth.require(headers, change).await?;
    let connections: Connections = s
        .connections
        .clone()
        .ok_or_else(|| ApiError::feature_off("Connections are not configured"))?;
    let app = connections
        .globus_app()
        .await?
        .filter(|a| a.enabled)
        .ok_or_else(|| ApiError::feature_off(NOT_SET_UP))?;
    Ok(Client::new(connections, app, user.id))
}

/// A page request's answer: what was asked, or what Globus needs from the person as
/// the same card a reply would show, or why not.
fn answered(
    client: &mut Client,
    result: Result<Value, Failure>,
    args: &Value,
) -> Result<Json<Value>, ApiError> {
    match result {
        Ok(value) => Ok(Json(value)),
        Err(Failure::NotConnected) => Err(ApiError::bad(format!(
            "Connect your Globus account under {} first",
            super::PAGE
        ))),
        Err(failure) => {
            let text = client.explain(failure, args);
            match client.take_card() {
                Some(need) => Ok(Json(json!({"need": need}))),
                None => Err(ApiError::bad(client.scrub(&text))),
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Search {
    #[serde(default)]
    query: String,
    #[serde(default)]
    scope: String,
}

/// Collections to pick from: by name, or the person's recent, own or shared ones.
pub(super) async fn collections(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Search>,
) -> Result<Json<Value>, ApiError> {
    let mut client = client(&s, &headers, false).await?;
    let query = input.query.trim();
    let scope = match input.scope.as_str() {
        scope @ ("mine" | "recent" | "shared") => scope,
        _ if query.is_empty() => "recent",
        _ => "all",
    };
    let found = client
        .find(query, scope, 25)
        .await
        .map(|(found, _)| json!({"collections": found}));
    answered(&mut client, found, &Value::Null)
}

#[derive(Deserialize)]
pub(super) struct Look {
    #[serde(default)]
    path: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    offset: u64,
}

/// One folder, for the page opening it.
pub(super) async fn open(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(collection): Path<Uuid>,
    Query(input): Query<Look>,
) -> Result<Json<Value>, ApiError> {
    let mut client = client(&s, &headers, false).await?;
    let collection = collection.to_string();
    let found = client
        .folder(
            &collection,
            Some(&input.path),
            input.hidden,
            input.offset.min(1_000_000),
        )
        .await
        .map(|folder| json!({"folder": folder.json()}));
    answered(&mut client, found, &json!({"collection_id": collection}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewFolder {
    path: String,
}

/// Makes a folder the person named on the page.
pub(super) async fn create(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(collection): Path<Uuid>,
    Json(input): Json<NewFolder>,
) -> Result<Json<Value>, ApiError> {
    let mut client = client(&s, &headers, true).await?;
    let args = json!({"collection_id": collection.to_string(), "path": input.path});
    let made = client.make_folder(&args).await.map(|_| json!({"ok": true}));
    answered(&mut client, made, &args)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ByHand {
    /// The reply whose card the person started it from.
    message: Uuid,
    /// As the transfer tool takes them.
    transfer: Value,
}

/// Starts a transfer the person laid out on a folder card. Pressing the button is
/// their approval, so nothing waits; the reply keeps the transfer's card.
pub(super) async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ByHand>,
) -> Result<Json<Value>, ApiError> {
    let mut client = client(&s, &headers, true).await?;
    plan(&input.transfer).map_err(ApiError::bad)?;
    let conversation: Uuid = sqlx::query_scalar(
        "SELECT c.id FROM messages m JOIN conversations c ON c.id=m.conversation_id WHERE m.id=$1 AND c.owner_id=$2 AND m.role='assistant'",
    )
    .bind(input.message)
    .bind(client.user)
    .fetch_optional(&client.connections.pool)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let place = Place {
        conversation: Some(conversation),
        run: None,
        message: Some(input.message),
        call: format!("{BY_HAND}{}", Uuid::new_v4()),
    };
    let started = client.transfer(&input.transfer, &place).await;
    let started = started.map(|_| json!({"card": client.take_card()}));
    answered(&mut client, started, &input.transfer)
}
/// How the record of a transfer started on the page names its call.
const BY_HAND: &str = "hand:";

#[derive(Deserialize)]
pub(super) struct Of {
    message: Uuid,
}

/// The transfers the person started by hand from a reply's folder card.
pub(super) async fn started(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Of>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let found: Vec<Recorded> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RECORDED} FROM globus_transfers WHERE message_id=$1 AND owner_id=$2 AND call_id LIKE '{BY_HAND}%' ORDER BY created_at LIMIT 50"
    )))
    .bind(input.message)
    .bind(user.id)
    .fetch_all(&s.store.pool)
    .await?;
    Ok(Json(
        json!({"cards": found.iter().map(Recorded::card).collect::<Vec<_>>()}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_a_file_is_text_or_nothing() {
        let whole = |cut: usize, text: &str| Some((cut, text.to_owned()));
        assert_eq!(text("é\nb".as_bytes(), false), whole(0, "é\nb"));
        // Cut through a character at the end, then at the start.
        assert_eq!(text(&"aé".as_bytes()[..2], false), whole(0, "a"));
        assert_eq!(text(&"éa".as_bytes()[1..], true), whole(1, "a"));
        assert_eq!(text(b"a\0b", false), None);
        assert_eq!(text(&[0x89, b'P', b'N', b'G'], false), None);
    }

    #[test]
    fn a_read_goes_on_where_the_text_before_it_ended() {
        // Three bytes each, in parts that end inside a character.
        let (whole, mut read, mut at) = ("測定値µ".repeat(9), String::new(), 0);
        while at < whole.len() {
            let part = &whole.as_bytes()[at..whole.len().min(at + 16)];
            let (cut, part) = text(part, at > 0).unwrap();
            assert_eq!(cut, 0);
            read.push_str(&part);
            at += cut + part.len();
        }
        assert_eq!(read, whole);
    }

    #[test]
    fn a_write_is_read_strictly() {
        assert_eq!(
            written(&json!({"path":"/a/b.txt","content":"x"})).unwrap(),
            ("/a/b.txt".into(), "x".into(), false)
        );
        for bad in [
            json!({"path":"/a/","content":"x"}),
            json!({"path":"/a"}),
            json!({"path":"/a","content":"x","overwrite":"true"}),
            json!({"path":"/a","content":"x".repeat(WRITTEN + 1)}),
        ] {
            assert!(written(&bad).is_err());
        }
    }
}
