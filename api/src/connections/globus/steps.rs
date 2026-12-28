//! The Globus steps of an app (apps/engine.rs): copying files and waiting until they
//! are there, listing a folder, reading and writing a text file, each as the person
//! the app runs for. A file or folder is named by its place: the collection's id and
//! the path on it, as the app's inputs and the steps before give it.
use super::{
    id, line, path, plan, size, wake_key, Client, Failure, Holder, Place, Plan, Recorded,
    LISTED_ASKED, MAX_ITEMS, MAX_LABEL, RECORDED,
};
use crate::connections::{output, Connections};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

/// The most entries a list step gives the steps after it.
const LISTED_MOST: usize = 1000;
/// The most entries such a step looks at for the names it wants: each thousand is one
/// more listing by the collection, counted against the person's rate limit.
const LOOKED_MOST: usize = 50_000;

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
    /// Whether this place is in one of these folders, as a call with a key needs. Paths
    /// Globus would work out itself are refused, as is anything that climbs. A symbolic
    /// link in a folder can still lead out of it: only the collection knows.
    pub fn inside(&self, folders: &[Spot]) -> Result<(), String> {
        let at = &self.path;
        self.plain()
            .map_err(|why| format!("a call with a key cannot use {at}: {why}"))?;
        let inside = folders
            .iter()
            .any(|f| f.collection == self.collection && at.starts_with(&f.path));
        if inside {
            Ok(())
        } else {
            Err(format!(
                "this key does not reach {at}. It works in the folders chosen when it was made"
            ))
        }
    }
    /// Whether the path says by itself where it is: from the top, with no `~`, `.`, `..`
    /// or empty part in it.
    pub fn plain(&self) -> Result<(), String> {
        let parts = self.path.strip_prefix('/').unwrap_or("~");
        let parts = parts.strip_suffix('/').unwrap_or(parts);
        if parts.starts_with('~') {
            return Err("name the whole path, without ~".into());
        }
        // A backslash separates folders too, on a personal collection on Windows.
        if !parts.is_empty()
            && parts
                .split(['/', '\\'])
                .any(|p| matches!(p, "" | "." | ".."))
        {
            return Err("its path must not have . or .. or // in it".into());
        }
        Ok(())
    }
    /// A path below this folder, which cannot lead out of it.
    pub fn below(&self, name: &str) -> Result<String, String> {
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
    /// `sync` is how Globus tells which files to replace: `checksum` or `mtime`.
    pub fn read(
        from: &Value,
        to: &Value,
        into: &str,
        label: &str,
        sync: &str,
    ) -> Result<Self, String> {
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
            "sync_level": sync,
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
    /// Stopped by Globus until the person acts there: why.
    Paused(String),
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
    let found: Vec<Recorded> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {RECORDED} FROM globus_transfers WHERE owner_id=$1 AND app_run_id=$2 ORDER BY created_at LIMIT 50"
    )))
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
            // The card of a transfer it did start is not something Globus needs.
            need: self
                .take_card()
                .filter(|card| card["kind"] == "globus-consent"),
            passing,
        }
    }

    /// Starts a copy, or finds the one this step of the run started before, and says
    /// how it stands.
    pub async fn copy(
        &mut self,
        holder: Holder,
        place: &str,
        copy: &Copy,
    ) -> Result<Copied, Trouble> {
        let started = self.copy_task(holder, place, copy).await;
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
                "skipped": found["files_skipped"],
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
            Some("INACTIVE") => {
                let why = line(&found["nice_status_short_description"], 200);
                Ok(Copied::Paused(match why.is_empty() {
                    true => "it does not say why".into(),
                    false => self.scrub(&why),
                }))
            }
            _ => Ok(Copied::Going(task)),
        }
    }

    async fn copy_task(
        &mut self,
        holder: Holder,
        place: &str,
        copy: &Copy,
    ) -> Result<String, Failure> {
        let run = holder.run;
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
            run: Some(holder),
            message: None,
            call: call.clone(),
        };
        let started = self.transfer(&copy.transfer, &place).await?;
        let recorded = find().await.map_err(unread)?;
        recorded.map(|task| task.to_string()).ok_or_else(|| {
            tracing::warn!(run = %run, "an app's transfer has no record: {started}");
            // Asked again, it is sent under the same id, which gives the same task.
            Failure::Unavailable(
                "The transfer was started, but Chat could not record it yet".into(),
            )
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
        let ending = ending.to_lowercase();
        let mut found = vec![];
        let mut offset = 0;
        let refused = |text: String| Trouble {
            text,
            need: None,
            passing: false,
        };
        loop {
            let at = Some(folder.path.as_str());
            let page = self
                .page(&folder.collection, at, false, offset, LISTED_ASKED)
                .await
                .map_err(|f| self.trouble(f, &args))?;
            for e in page.entries() {
                let name = e["name"].as_str().unwrap_or("");
                let kind = e["type"].as_str().unwrap_or("");
                if !ending.is_empty() && (kind == "dir" || !name.to_lowercase().ends_with(&ending))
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
                return Err(refused(format!(
                    "{} holds more than {LISTED_MOST} entries. List a smaller folder, or only names with one ending",
                    folder.path
                )));
            }
            // Moved on by what came, since Globus may send fewer than asked for.
            let came = page.entries().len();
            if !page.goes_on() || came == 0 {
                return Ok(Value::Array(found));
            }
            offset += came as u64;
            if offset >= LOOKED_MOST as u64 {
                return Err(refused(format!(
                    "{} holds more than {LOOKED_MOST} entries, too many to look through. List a smaller folder",
                    folder.path
                )));
            }
        }
    }

    /// A text file, whole.
    pub async fn contents(&mut self, file: &Spot) -> Result<Value, Trouble> {
        let args = json!({"collection_id": file.collection});
        let text = self.whole(&file.collection, &file.path).await;
        text.map(Value::String).map_err(|f| self.trouble(f, &args))
    }

    /// Writes a text file into a folder and gives its place. A run that lasts may have
    /// written it already, just before a restart, so for one a file that is there with
    /// the same text is the step done.
    pub async fn save(
        &mut self,
        folder: &Spot,
        name: &str,
        content: &str,
        overwrite: bool,
        lasts: bool,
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
        let mut written = self.write(&args).await;
        if lasts && matches!(written, Err(Failure::Refused(_) | Failure::Unavailable(_))) {
            match self.whole(&folder.collection, &at).await {
                Ok(text) if text == content => written = Ok(String::new()),
                // What is there could not be read, which may be this step's own file, so
                // the run looks again later rather than fail on it.
                Err(failure @ Failure::Unavailable(_))
                    if matches!(written, Err(Failure::Refused(_))) =>
                {
                    return Err(self.trouble(failure, &args));
                }
                _ => {}
            }
        }
        match written {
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

    /// Cancels what an ended run still has moving, and says how many transfers may be
    /// moving still. One that was only being sent when the run ended is sent once more
    /// under its id, which gives its task, and then cancelled.
    async fn cancel_run(&mut self, run: Uuid) -> Result<usize, sqlx::Error> {
        let pool = self.connections.pool.clone();
        // These first: one that gets its record in between is among the transfers below.
        let sent: Vec<(Uuid, Value, Option<Uuid>, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT submission_id, document, task_id, call_id FROM globus_submissions s WHERE {OF_RUN_SENT}"
        )))
        .bind(run)
        .fetch_all(&pool)
        .await?;
        let mut missed = 0;
        for (submission, document, task, call) in sent {
            let task = match task {
                Some(task) => Ok(task),
                None => self
                    .submit(submission, &document, true)
                    .await
                    .map(|(t, _)| t),
            };
            let task = match task {
                Ok(task) => task,
                // Turned down, so nothing is moving.
                Err(Failure::Refused(_)) => continue,
                Err(_) => {
                    missed += 1;
                    continue;
                }
            };
            // Recorded, so the run's page shows what became of it.
            let place = Place {
                conversation: None,
                // Nobody holds the run any more; the record takes only its id.
                run: Some(Holder {
                    run,
                    claim: Uuid::nil(),
                }),
                message: None,
                call,
            };
            let recorded = match Plan::of(&document) {
                Ok(plan) => self
                    .keep_transfer(&plan, &place, submission, task)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            if !recorded && self.cancel(&json!({"task_id": task})).await.is_err() {
                missed += 1;
            }
        }
        let going: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT task_id FROM globus_transfers WHERE {OF_RUN_GOING}"
        )))
        .bind(run)
        .fetch_all(&pool)
        .await?;
        for task in going {
            if self.cancel(&json!({"task_id": task})).await.is_err() {
                missed += 1;
            }
        }
        Ok(missed)
    }
}

/// The transfers of run $1 that may be moving, and what it sent that has no record yet.
const OF_RUN_GOING: &str = "app_run_id=$1 AND status IN ('ACTIVE','INACTIVE')";
const OF_RUN_SENT: &str = "s.app_run_id=$1 AND NOT EXISTS (SELECT 1 FROM globus_transfers t WHERE t.owner_id=s.owner_id AND t.submission_id=s.submission_id)";

/// Cancels the transfers of a run that has ended, as the person it ran for. False when
/// one may still be moving, because Globus or its settings could not be reached.
pub async fn cancel_run(
    pool: &sqlx::PgPool,
    connections: Option<&Connections>,
    user: Uuid,
    run: Uuid,
) -> Result<bool, sqlx::Error> {
    let any: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM globus_transfers WHERE {OF_RUN_GOING}) OR EXISTS (SELECT 1 FROM globus_submissions s WHERE {OF_RUN_SENT})"
    )))
    .bind(run)
    .fetch_one(pool)
    .await?;
    if !any {
        return Ok(true);
    }
    let Some(connections) = connections else {
        return Ok(false);
    };
    let missed = match client(connections, user).await {
        Ok(mut globus) => globus.cancel_run(run).await?,
        Err(_) => return Ok(false),
    };
    if missed > 0 {
        tracing::warn!(run = %run, missed, "could not cancel every transfer of an ended app run");
    }
    Ok(missed == 0)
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
            "checksum",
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
            "mtime",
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
    fn a_key_reaches_its_folders_and_nothing_a_path_could_climb_to() {
        let at = |collection: &str, path: &str| {
            Spot::read(&json!({"collection": collection, "path": path})).unwrap()
        };
        let folders = [at(A, "/lab/in/")];
        let reaches = |collection: &str, path: &str| at(collection, path).inside(&folders);
        reaches(A, "/lab/in/").unwrap();
        reaches(A, "/lab/in/run-7/notes.txt").unwrap();
        assert!(reaches(B, "/lab/in/notes.txt").is_err());
        for outside in [
            "/lab/",
            "/lab/in",
            "/lab/inside/x",
            "/lab/in/../secret",
            "/lab/in/..",
            "/lab/in/./x",
            "/lab/in//x",
            "/lab/in/..\\secret",
            "/lab//in/x",
            "//lab/in/x",
            "/~/lab/in/x",
            "/~ada/x",
        ] {
            assert!(reaches(A, outside).is_err(), "{outside}");
        }
        // The top of a collection is a folder like any other.
        at(A, "/etc/hosts").inside(&[at(A, "/")]).unwrap();
        assert!(at(A, "/~/x").inside(&[at(A, "/")]).is_err());
    }

    #[test]
    fn a_plan_reads_back_from_the_document_it_was_sent_as() {
        let copy = Copy::read(
            &json!([{"collection": A, "path": "/a.csv"}, {"collection": A, "path": "/b/"}]),
            &json!({"collection": B, "path": "/scratch/"}),
            "",
            "Copy in",
            "checksum",
        )
        .unwrap();
        let sent = plan(&copy.transfer).unwrap();
        assert_eq!(Plan::of(&sent.document("sub-1")), Ok(sent));
    }

    #[test]
    fn a_copy_that_makes_no_sense_is_refused_before_globus_is_asked() {
        let to = json!({"collection": B, "path": "/scratch/"});
        let bad = |from: Value, to: &Value, into: &str| {
            Copy::read(&from, to, into, "", "checksum").unwrap_err()
        };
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
