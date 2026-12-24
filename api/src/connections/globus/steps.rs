//! The Globus steps of an app (apps/engine.rs): copying files and waiting until they
//! are there, listing a folder, reading and writing a text file, each as the person
//! the app runs for. A file or folder is named by its place: the collection's id and
//! the path on it, as the app's inputs and the steps before give it.
use super::{
    id, line, path, plan, size, wake_key, Client, Failure, Place, Recorded, LISTED, MAX_ITEMS,
    MAX_LABEL, RECORDED,
};
use crate::connections::{output, Connections};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

/// The most entries a list step gives the steps after it.
const LISTED_MOST: usize = 1000;

/// A file or folder on a collection. A folder's path ends in a slash.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub collection: String,
    pub path: String,
}

impl Spot {
    /// Reads `{"collection": id, "path": "/…"}`; other fields, such as a name, are let be.
    pub fn read(value: &Value) -> Result<Self, String> {
        if !value.is_object() {
            return Err("name a file or folder on Globus: an input of that type, or what an earlier Globus step gave".into());
        }
        let collection = id(value, "collection", "a collection")
            .map_err(|_| "its collection must be a collection's id")?;
        let at = path(&value["path"], "path")?;
        if !at.starts_with('/') {
            return Err("its path must start with /".into());
        }
        Ok(Self {
            collection,
            path: at,
        })
    }
    pub fn folder(value: &Value) -> Result<Self, String> {
        let mut spot = Self::read(value)?;
        if !spot.path.ends_with('/') {
            spot.path.push('/');
        }
        Ok(spot)
    }
    pub fn json(&self) -> Value {
        json!({"collection": self.collection, "path": self.path})
    }
    /// The last part of its path, without a folder's slash.
    fn name(&self) -> &str {
        self.path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
    }
    /// A path below this folder, which cannot lead out of it.
    fn below(&self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty()
            || name
                .trim_end_matches('/')
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(format!(
                "“{}” is not a name inside the folder",
                output::head(name, 200)
            ));
        }
        Ok(format!("{}{name}", self.path))
    }
}

/// What the copy step asks of Globus: everything in `from` under its own name in the
/// folder `to`, or in the folder `into` below it.
#[derive(Debug, Clone, PartialEq)]
pub struct Copy {
    transfer: Value,
    into: Spot,
    items: Vec<Value>,
}
impl Copy {
    pub fn read(from: &Value, to: &Value, into: &str, label: &str) -> Result<Self, String> {
        let from: Vec<Spot> = match from {
            Value::Array(list) => list.iter().map(Spot::read).collect::<Result<_, _>>()?,
            one => vec![Spot::read(one)?],
        };
        let first = from.first().ok_or("there is nothing to copy")?;
        if from.len() > MAX_ITEMS {
            return Err(format!(
                "one copy takes at most {MAX_ITEMS} files and folders; copy the folder that holds them"
            ));
        }
        if from.iter().any(|f| f.collection != first.collection) {
            return Err("what it copies must all be on one collection".into());
        }
        let mut into_spot = Spot::folder(to)?;
        if !into.trim().is_empty() {
            into_spot = Spot::folder(
                &json!({"collection": into_spot.collection, "path": into_spot.below(into)?}),
            )?;
        }
        let mut names = std::collections::HashSet::new();
        let mut items = vec![];
        let mut copied = vec![];
        for spot in &from {
            let name = spot.name();
            if name.is_empty() {
                return Err("it cannot copy a whole collection; name a folder in it".into());
            }
            if !names.insert(name) {
                return Err(format!("two of the files are called {name}"));
            }
            let folder = spot.path.ends_with('/');
            let there = format!("{}{name}{}", into_spot.path, if folder { "/" } else { "" });
            if spot.collection == into_spot.collection && spot.path == there {
                return Err(format!("{there} is already where it would be copied to"));
            }
            items.push(
                json!({"source_path": spot.path, "destination_path": there, "recursive": folder}),
            );
            copied.push(json!({"collection": into_spot.collection, "path": there}));
        }
        // A label Globus takes: one short line.
        let label: String = line(&json!(label), MAX_LABEL);
        let transfer = json!({
            "source_collection": first.collection,
            "destination_collection": into_spot.collection,
            "items": items,
            "label": label,
            "sync_level": "mtime",
        });
        plan(&transfer)?;
        Ok(Self {
            transfer,
            into: into_spot,
            items: copied,
        })
    }

    /// Where the next steps find what was copied: the one file or folder there, or,
    /// for several, the folder that holds them.
    fn copied(&self) -> &str {
        match self.items.as_slice() {
            [one] => one["path"].as_str().unwrap_or(&self.into.path),
            _ => &self.into.path,
        }
    }
}

/// How a copy stands after a look at it.
pub enum Copied {
    Done(Value),
    /// Under way: the task to wait on.
    Going(String),
}

/// Why a step did not do its work.
pub struct Trouble {
    pub text: String,
    /// What Globus needs from the person, as the card a chat would show.
    pub need: Option<Value>,
    /// Globus could not be reached: the same step may work later.
    pub passing: bool,
}

/// The name of a step's transfer in its record: the same each time a run is taken up,
/// so a transfer already started is followed, not started again.
fn call(run: Uuid, place: &str) -> String {
    let digest = Sha256::digest(place.as_bytes());
    let short: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("run:{}:{short}", run.simple())
}

/// The person's Globus for an app's step.
pub async fn client(connections: &Connections, user: Uuid) -> Result<Client, Trouble> {
    let app = connections.globus_app().await.map_err(|_| Trouble {
        text: "Chat could not read its Globus settings".into(),
        need: None,
        passing: true,
    })?;
    match app.filter(|a| a.enabled) {
        Some(app) => Ok(Client::new(connections.clone(), app, user)),
        None => Err(Trouble {
            text: "Globus is not set up on this server".into(),
            need: None,
            passing: false,
        }),
    }
}

/// The transfers a person's run started, as cards.
pub async fn cards(pool: &sqlx::PgPool, user: Uuid, run: Uuid) -> Result<Vec<Value>, sqlx::Error> {
    let found: Vec<Recorded> = sqlx::query_as(&format!(
        "SELECT {RECORDED} FROM globus_transfers WHERE owner_id=$1 AND app_run_id=$2 ORDER BY created_at LIMIT 50"
    ))
    .bind(user)
    .bind(run)
    .fetch_all(pool)
    .await?;
    Ok(found.iter().map(Recorded::card).collect())
}

impl Client {
    /// A failure as an app's step tells it: what Globus needs comes as a card.
    fn trouble(&mut self, failure: Failure, args: &Value) -> Trouble {
        let passing = matches!(failure, Failure::Unavailable(_));
        let plain = match &failure {
            Failure::NotConnected => Some(format!(
                "Connect your Globus account under {} first",
                super::PAGE
            )),
            Failure::Reconnect => Some("Your Globus sign-in has ended. Connect it again".into()),
            Failure::Consent { .. } => Some("Globus needs your consent for this collection".into()),
            Failure::Authorization { .. } => {
                Some("Globus needs you to sign in again for this collection".into())
            }
            _ => None,
        };
        let told = self.explain(failure, args);
        Trouble {
            text: self.scrub(&plain.unwrap_or(told)),
            need: self.take_card(),
            passing,
        }
    }

    /// Starts a copy, or finds the one this step of the run started before, and says
    /// how it stands.
    pub async fn copy(&mut self, run: Uuid, place: &str, copy: &Copy) -> Result<Copied, Trouble> {
        let started = self.copy_task(run, place, copy).await;
        let task = started.map_err(|f| self.trouble(f, &copy.transfer))?;
        let (found, errors) = self
            .look(&task)
            .await
            .map_err(|f| self.trouble(f, &Value::Null))?;
        self.card = None;
        match found["status"].as_str() {
            Some("SUCCEEDED") => Ok(Copied::Done(json!({
                "collection": copy.into.collection,
                "path": copy.copied(),
                "folder": copy.into.json(),
                "items": copy.items,
                "task": task,
                "files": found["files_transferred"],
                "bytes": found["bytes_transferred"],
            }))),
            Some("FAILED") => {
                let why = [
                    line(&found["fatal_error"]["description"], 400),
                    errors.join("; "),
                    line(&found["nice_status_short_description"], 200),
                ]
                .into_iter()
                .find(|w| !w.is_empty())
                .unwrap_or_else(|| "Globus did not say why".into());
                Err(Trouble {
                    text: self.scrub(&format!("The copy did not finish: {why}")),
                    need: None,
                    passing: false,
                })
            }
            _ => Ok(Copied::Going(task)),
        }
    }

    async fn copy_task(&mut self, run: Uuid, place: &str, copy: &Copy) -> Result<String, Failure> {
        let call = call(run, place);
        let pool = self.connections.pool.clone();
        let user = self.user;
        let find = || {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT task_id FROM globus_transfers WHERE owner_id=$1 AND app_run_id=$2 AND call_id=$3",
            )
            .bind(user)
            .bind(run)
            .bind(call.clone())
            .fetch_optional(&pool)
        };
        let unread =
            |_| Failure::Unavailable("Chat could not read its record of the transfer".into());
        if let Some(task) = find().await.map_err(unread)? {
            return Ok(task.to_string());
        }
        let place = Place {
            conversation: None,
            run: Some(run),
            message: None,
            call: call.clone(),
        };
        let started = self.transfer(&copy.transfer, &place).await?;
        let recorded = find().await.map_err(unread)?;
        recorded.map(|task| task.to_string()).ok_or_else(|| {
            tracing::warn!(run = %run, "an app's transfer has no record: {started}");
            Failure::Refused("The transfer was started, but Chat could not record it. Look for it on Globus before running this again.".into())
        })
    }

    /// Waits a while for a transfer, less if something hears that it ended.
    pub async fn pause(&self, task: &str, most: Duration) {
        self.connections.wakeups.wait(&wake_key(task), most).await;
    }

    /// The entries of a folder, folders first, each a place the next steps can take.
    /// With `ending`, only files whose name ends in it.
    pub async fn entries(&mut self, folder: &Spot, ending: &str) -> Result<Value, Trouble> {
        let args = json!({"collection_id": folder.collection});
        let mut found = vec![];
        let mut offset = 0;
        loop {
            let page = self
                .folder(&folder.collection, Some(&folder.path), false, offset)
                .await
                .map_err(|f| self.trouble(f, &args))?;
            for e in page.entries() {
                let name = e["name"].as_str().unwrap_or("");
                let kind = e["type"].as_str().unwrap_or("");
                if !ending.is_empty()
                    && (kind == "dir" || !name.to_lowercase().ends_with(&ending.to_lowercase()))
                {
                    continue;
                }
                let slash = if kind == "dir" { "/" } else { "" };
                found.push(json!({
                    "collection": folder.collection,
                    "path": format!("{}{name}{slash}", page.path),
                    "name": name,
                    "type": if kind == "dir" { "folder" } else { kind },
                    "size": e["size"],
                    "modified": e["modified"],
                }));
            }
            if found.len() > LISTED_MOST {
                return Err(Trouble {
                    text: format!(
                        "{} holds more than {LISTED_MOST} entries. List a smaller folder, or only names with one ending",
                        folder.path
                    ),
                    need: None,
                    passing: false,
                });
            }
            if !page.goes_on() {
                return Ok(Value::Array(found));
            }
            offset += LISTED as u64;
        }
    }

    /// A text file, whole.
    pub async fn contents(&mut self, file: &Spot) -> Result<Value, Trouble> {
        let args = json!({"collection_id": file.collection});
        let text = self.whole(&file.collection, &file.path).await;
        text.map(Value::String).map_err(|f| self.trouble(f, &args))
    }

    /// Writes a text file into a folder and gives its place.
    pub async fn save(
        &mut self,
        folder: &Spot,
        name: &str,
        content: &str,
        overwrite: bool,
    ) -> Result<Value, Trouble> {
        let refused = |text: String| Trouble {
            text,
            need: None,
            passing: false,
        };
        let at = folder.below(name).map_err(refused)?;
        let args = json!({
            "collection_id": folder.collection,
            "path": at,
            "content": content,
            "overwrite": overwrite,
        });
        match self.write(&args).await {
            Ok(_) => Ok(json!({
                "collection": folder.collection,
                "path": at,
                "name": name.trim(),
                "size": size(content.len() as f64),
            })),
            // Whether an unanswered write arrived is not known, so it is not sent again.
            Err(failure) => {
                let trouble = self.trouble(failure, &args);
                Err(Trouble {
                    passing: false,
                    ..trouble
                })
            }
        }
    }

    /// Cancels what a run still has moving. Says how many transfers were asked to stop
    /// and how many Globus did not take the cancel for.
    pub async fn cancel_run(&mut self, run: Uuid) -> (usize, usize) {
        let going: Vec<Recorded> = sqlx::query_as(&format!(
            "SELECT {RECORDED} FROM globus_transfers WHERE owner_id=$1 AND app_run_id=$2 AND status IN ('ACTIVE','INACTIVE')"
        ))
        .bind(self.user)
        .bind(run)
        .fetch_all(&self.connections.pool)
        .await
        .unwrap_or_default();
        let (mut stopped, mut missed) = (0, 0);
        for transfer in going {
            let args = json!({"task_id": transfer.task_id.to_string()});
            match self.cancel(&args).await {
                Ok(_) => stopped += 1,
                Err(_) => missed += 1,
            }
        }
        (stopped, missed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0a1b2c3d-0000-4000-8000-000000000001";
    const B: &str = "0a1b2c3d-0000-4000-8000-000000000002";

    #[test]
    fn a_copy_puts_each_thing_under_its_own_name() {
        let to = json!({"collection": B, "path": "/scratch/ada"});
        let one = Copy::read(
            &json!({"collection": A, "path": "/data/run-7/", "name": "Archive"}),
            &to,
            " results/today ",
            "Copy in",
        )
        .unwrap();
        assert_eq!(
            one.transfer["items"],
            json!([{"source_path": "/data/run-7/", "destination_path": "/scratch/ada/results/today/run-7/", "recursive": true}])
        );
        assert_eq!(one.into.path, "/scratch/ada/results/today/");
        assert_eq!(one.copied(), "/scratch/ada/results/today/run-7/");
        let several = Copy::read(
            &json!([{"collection": A, "path": "/a.csv"}, {"collection": A, "path": "/b/c.csv"}]),
            &to,
            "",
            "",
        )
        .unwrap();
        assert_eq!(
            several.items,
            vec![
                json!({"collection": B, "path": "/scratch/ada/a.csv"}),
                json!({"collection": B, "path": "/scratch/ada/c.csv"})
            ]
        );
        assert_eq!(several.copied(), "/scratch/ada/");
    }

    #[test]
    fn a_copy_that_makes_no_sense_is_refused_before_globus_is_asked() {
        let to = json!({"collection": B, "path": "/scratch/"});
        let bad =
            |from: Value, to: &Value, into: &str| Copy::read(&from, to, into, "").unwrap_err();
        assert!(bad(json!([]), &to, "").contains("nothing"));
        assert!(bad(json!("a file"), &to, "").contains("name a file"));
        assert!(bad(json!({"collection": A, "path": "/"}), &to, "").contains("whole collection"));
        assert!(bad(json!({"collection": A, "path": "data"}), &to, "").contains("start with /"));
        assert!(bad(json!({"collection": A, "path": "/d"}), &to, "../up").contains("inside"));
        assert!(bad(json!({"collection": A, "path": "/d"}), &to, "/etc").contains("inside"));
        assert!(bad(
            json!([{"collection": A, "path": "/x/d"}, {"collection": A, "path": "/y/d"}]),
            &to,
            ""
        )
        .contains("two of"));
        assert!(bad(
            json!([{"collection": A, "path": "/x"}, {"collection": B, "path": "/y"}]),
            &to,
            ""
        )
        .contains("one collection"));
        assert!(bad(json!({"collection": B, "path": "/scratch/d"}), &to, "").contains("already"));
    }
}
