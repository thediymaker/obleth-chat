//! What an app is and how it runs. An app is a list of steps over typed inputs; Decide
//! and If hold paths of their own steps, of which exactly one runs, and For each runs
//! its steps once per item. A step reads the run through `{{...}}` references: a
//! string that is only a reference takes the value itself, anything else gets it as
//! text. Every step runs inside Chat: models through the gateway as the run's person,
//! knowledge through its search, HTTP through the public-only client, Globus as the
//! run's person, and code in QuickJS (code.rs). A run that lasts (lasting.rs) keeps what
//! each step gave, so it can be taken up again where it was. What a step gave is held
//! once and shared by the steps that read it, and a run holds only so much (room.rs).
use super::{
    code,
    lasting::Hold,
    room::{self, preview, weigh, Full, Held, Room, Share},
};
use crate::{
    auth::Identity,
    connections::globus::steps::{self as globus, Copied, Copy, Spot, Trouble},
    AppState,
};
use futures_util::{future::BoxFuture, stream, StreamExt, TryStreamExt};
use serde::{ser::SerializeMap, Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const MAX_STEPS: usize = 60;
const MAX_DEPTH: usize = 4;
const MAX_INPUTS: usize = 20;
const MAX_PATHS: usize = 10;
const MAX_ITEMS: usize = 100;
const MODEL_TIMEOUT: Duration = Duration::from_secs(180);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_BYTES: usize = 1024 * 1024;
/// How much of each step's output the trace keeps.
const PREVIEW_BYTES: usize = 2000;
/// The most steps one run takes, each pass of a For each counted: loops inside loops
/// multiply, and a run that long is a mistake in its steps.
const MAX_RUN_STEPS: usize = 20_000;
/// How many steps the trace keeps: the first ones, and a failure after them.
pub(super) const MAX_TRACE: usize = 1000;
/// How long a run that lasts waits for the person to give Globus what it needs.
const NEED_WAIT: Duration = Duration::from_secs(60 * 60);
/// How long such a run puts up with Globus not answering.
const PASSING_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long such a run waits for the others here to leave it room. Runs that wait for
/// each other all have some, so this ends it.
const ROOM_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long any other run waits: often it is its own steps, side by side, that fill it.
const ROOM_WAIT_SHORT: Duration = Duration::from_secs(60);
/// Between looks at a transfer: soon at first, then once a minute.
const LOOK_FIRST: Duration = Duration::from_secs(5);
const LOOK_LONGEST: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    #[serde(default)]
    pub inputs: Vec<Field>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: Kind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Text,
    Number,
    Boolean,
    Json,
    /// A file on Globus, as `{"collection": id, "path": "/…"}`.
    File,
    /// A folder on Globus, the same way; its path ends in a slash.
    Folder,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Agent {
        id: String,
        #[serde(default)]
        title: String,
        model: String,
        #[serde(default)]
        instructions: String,
        prompt: String,
        /// Read the reply as JSON.
        #[serde(default)]
        json: bool,
    },
    Decide {
        id: String,
        #[serde(default)]
        title: String,
        model: String,
        /// What the model is asked, such as "What is the question about?"
        #[serde(default)]
        question: String,
        /// What it judges, such as "{{inputs.question}}".
        input: String,
        paths: Vec<Choice>,
        #[serde(default)]
        otherwise: Vec<Step>,
    },
    If {
        id: String,
        #[serde(default)]
        title: String,
        paths: Vec<Branch>,
        #[serde(default)]
        otherwise: Vec<Step>,
    },
    ForEach {
        id: String,
        #[serde(default)]
        title: String,
        items: String,
        steps: Vec<Step>,
        #[serde(default)]
        concurrency: Option<u8>,
    },
    Search {
        id: String,
        #[serde(default)]
        title: String,
        /// None searches the project's collections.
        #[serde(default)]
        collections: Vec<Uuid>,
        query: String,
        #[serde(default)]
        limit: Option<u8>,
    },
    Http {
        id: String,
        #[serde(default)]
        title: String,
        #[serde(default = "get")]
        method: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        body: Option<Value>,
    },
    Code {
        id: String,
        #[serde(default)]
        title: String,
        code: String,
    },
    /// Copies files or folders between Globus collections and waits until they are there.
    CopyFiles {
        id: String,
        #[serde(default)]
        title: String,
        /// A file or folder, or a list of them: a reference such as "{{inputs.data}}".
        from: Value,
        /// The folder they go to.
        to: Value,
        /// A folder below it, made when it is not there.
        #[serde(default)]
        into: String,
        /// Which files already there it replaces.
        #[serde(default)]
        replace: Replace,
    },
    ListFolder {
        id: String,
        #[serde(default)]
        title: String,
        folder: Value,
        /// Only files whose name ends in this, such as ".csv".
        #[serde(default)]
        ending: String,
    },
    ReadFile {
        id: String,
        #[serde(default)]
        title: String,
        file: Value,
    },
    WriteFile {
        id: String,
        #[serde(default)]
        title: String,
        folder: Value,
        name: String,
        content: String,
        #[serde(default)]
        overwrite: bool,
    },
    Response {
        id: String,
        #[serde(default)]
        title: String,
        value: Value,
    },
}
/// Which files at the destination a copy replaces.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Replace {
    /// Those whose contents differ, so what is there afterwards is what was copied.
    #[default]
    Different,
    /// Only those older than the file to copy.
    Newer,
}
impl Replace {
    /// Globus's name for it.
    fn sync(self) -> &'static str {
        match self {
            Replace::Different => "checksum",
            Replace::Newer => "mtime",
        }
    }
}
fn get() -> String {
    "GET".into()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    /// Every rule must hold.
    pub when: Vec<Rule>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

/// A rule is a reference, a test and, for the tests that compare, what to compare
/// with; or one JavaScript expression.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub test: Option<Test>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Test {
    IsEmpty,
    NotEmpty,
    Equals,
    NotEquals,
    Contains,
    MoreThan,
    LessThan,
}

impl Step {
    pub fn id(&self) -> &str {
        match self {
            Step::Agent { id, .. }
            | Step::Decide { id, .. }
            | Step::If { id, .. }
            | Step::ForEach { id, .. }
            | Step::Search { id, .. }
            | Step::Http { id, .. }
            | Step::Code { id, .. }
            | Step::CopyFiles { id, .. }
            | Step::ListFolder { id, .. }
            | Step::ReadFile { id, .. }
            | Step::WriteFile { id, .. }
            | Step::Response { id, .. } => id,
        }
    }
    /// Its title, or its id when it has none.
    pub(super) fn name(&self) -> &str {
        match self.title() {
            "" => self.id(),
            title => title,
        }
    }
    fn title(&self) -> &str {
        match self {
            Step::Agent { title, .. }
            | Step::Decide { title, .. }
            | Step::If { title, .. }
            | Step::ForEach { title, .. }
            | Step::Search { title, .. }
            | Step::Http { title, .. }
            | Step::Code { title, .. }
            | Step::CopyFiles { title, .. }
            | Step::ListFolder { title, .. }
            | Step::ReadFile { title, .. }
            | Step::WriteFile { title, .. }
            | Step::Response { title, .. } => title,
        }
    }
    fn kind(&self) -> &'static str {
        match self {
            Step::Agent { .. } => "agent",
            Step::Decide { .. } => "decide",
            Step::If { .. } => "if",
            Step::ForEach { .. } => "for_each",
            Step::Search { .. } => "search",
            Step::Http { .. } => "http",
            Step::Code { .. } => "code",
            Step::CopyFiles { .. } => "copy_files",
            Step::ListFolder { .. } => "list_folder",
            Step::ReadFile { .. } => "read_file",
            Step::WriteFile { .. } => "write_file",
            Step::Response { .. } => "response",
        }
    }
    /// Whether the step works on Globus as the run's person.
    pub(super) fn globus(&self) -> bool {
        matches!(
            self,
            Step::CopyFiles { .. }
                | Step::ListFolder { .. }
                | Step::ReadFile { .. }
                | Step::WriteFile { .. }
        )
    }
    /// Whether the step only leads to others: what it gave is theirs.
    fn leads(&self) -> bool {
        matches!(
            self,
            Step::Decide { .. } | Step::If { .. } | Step::ForEach { .. }
        )
    }
    /// What the trace says beside the step: how much a copy left alone, and why.
    fn remark(&self, gave: &Value) -> Option<String> {
        let Step::CopyFiles { replace, .. } = self else {
            return None;
        };
        let skipped = gave["skipped"].as_u64().filter(|n| *n > 0)?;
        let (files, were) = match skipped {
            1 => ("1 file", "was"),
            _ => (&*format!("{skipped} files"), "were"),
        };
        Some(match replace {
            Replace::Different => format!("{files} {were} there already, with the same contents"),
            Replace::Newer => {
                format!("{files} {were} not copied: the one there is as new or newer")
            }
        })
    }
    /// Whether what the step gave is all an item of a loop needs to keep.
    fn stands_alone(&self) -> bool {
        !self.leads() && !matches!(self, Step::Response { .. })
    }
    /// Every text the step fills in before it does its work.
    fn texts(&self) -> Vec<&str> {
        fn within<'v>(value: &'v Value, out: &mut Vec<&'v str>) {
            match value {
                Value::String(text) => out.push(text),
                Value::Array(list) => list.iter().for_each(|v| within(v, out)),
                Value::Object(map) => map.values().for_each(|v| within(v, out)),
                _ => {}
            }
        }
        let mut out = vec![];
        match self {
            Step::Agent {
                instructions,
                prompt,
                ..
            } => out.extend([instructions.as_str(), prompt]),
            Step::Decide {
                question, input, ..
            } => out.extend([question.as_str(), input]),
            Step::Search { query, .. } => out.push(query),
            Step::Http {
                url, headers, body, ..
            } => {
                out.push(url);
                out.extend(headers.values().map(String::as_str));
                if let Some(body) = body {
                    within(body, &mut out);
                }
            }
            Step::CopyFiles { from, to, into, .. } => {
                within(from, &mut out);
                within(to, &mut out);
                out.push(into);
            }
            Step::ListFolder { folder, ending, .. } => {
                within(folder, &mut out);
                out.push(ending);
            }
            Step::ReadFile { file, .. } => within(file, &mut out),
            Step::WriteFile {
                folder,
                name,
                content,
                ..
            } => {
                within(folder, &mut out);
                out.extend([name.as_str(), content]);
            }
            Step::Response { value, .. } => within(value, &mut out),
            // A rule compares one value at a time; code sees the whole run.
            Step::If { .. } | Step::ForEach { .. } | Step::Code { .. } => {}
        }
        out
    }
    /// The step lists this step holds.
    pub(super) fn children(&self) -> Vec<&[Step]> {
        match self {
            Step::Decide {
                paths, otherwise, ..
            } => paths
                .iter()
                .map(|p| p.steps.as_slice())
                .chain([otherwise.as_slice()])
                .collect(),
            Step::If {
                paths, otherwise, ..
            } => paths
                .iter()
                .map(|p| p.steps.as_slice())
                .chain([otherwise.as_slice()])
                .collect(),
            Step::ForEach { steps, .. } => vec![steps.as_slice()],
            _ => vec![],
        }
    }
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl Definition {
    /// Checks the shape a run relies on, so a saved app can always start.
    pub fn validate(&self) -> Result<(), String> {
        if self.inputs.len() > MAX_INPUTS {
            return Err(format!("An app takes at most {MAX_INPUTS} inputs"));
        }
        let mut names = HashSet::new();
        for f in &self.inputs {
            if !valid_name(&f.name) {
                return Err(format!(
                    "Input “{}”: use lowercase letters, digits and _, starting with a letter",
                    f.name
                ));
            }
            if !names.insert(f.name.as_str()) {
                return Err(format!("Two inputs are called “{}”", f.name));
            }
        }
        let mut ids = HashSet::new();
        let mut count = 0;
        check(&self.steps, 0, &mut ids, &mut count)
    }

    /// Whether any of its steps works on Globus.
    pub fn uses_globus(&self) -> bool {
        fn any(steps: &[Step]) -> bool {
            steps
                .iter()
                .any(|s| s.globus() || s.children().into_iter().any(any))
        }
        any(&self.steps)
    }
}

/// Whether a field naming a place on Globus is filled in: a reference, or the place.
fn names_a_place(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("{{"),
        Value::Object(place) => ["collection", "path"].iter().all(|key| {
            place
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|v| !v.trim().is_empty())
        }),
        Value::Array(list) => !list.is_empty() && list.iter().all(names_a_place),
        _ => false,
    }
}

fn check<'a>(
    steps: &'a [Step],
    depth: usize,
    ids: &mut HashSet<&'a str>,
    count: &mut usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("Paths can be nested at most {MAX_DEPTH} deep"));
    }
    for step in steps {
        *count += 1;
        if *count > MAX_STEPS {
            return Err(format!("An app has at most {MAX_STEPS} steps"));
        }
        let id = step.id();
        if !valid_name(id) {
            return Err(format!(
                "Step “{id}”: its id uses lowercase letters, digits and _, starting with a letter"
            ));
        }
        if !ids.insert(id) {
            return Err(format!("Two steps are called “{id}”"));
        }
        let at = |message: &str| format!("Step “{id}”: {message}");
        match step {
            Step::Agent { model, prompt, .. } => {
                if model.trim().is_empty() || prompt.trim().is_empty() {
                    return Err(at("choose a model and write the prompt"));
                }
            }
            Step::Decide {
                model,
                input,
                paths,
                ..
            } => {
                if model.trim().is_empty() || input.trim().is_empty() {
                    return Err(at("choose a model and what it judges"));
                }
                if paths.is_empty() || paths.len() > MAX_PATHS {
                    return Err(at(&format!("give it 1 to {MAX_PATHS} paths")));
                }
                if paths.iter().any(|p| p.name.trim().is_empty()) {
                    return Err(at("every path needs a name"));
                }
            }
            Step::If { paths, .. } => {
                if paths.is_empty() || paths.len() > MAX_PATHS {
                    return Err(at(&format!("give it 1 to {MAX_PATHS} paths")));
                }
                for rule in paths.iter().flat_map(|p| &p.when) {
                    let plain = rule.value.is_some() && rule.test.is_some();
                    if plain == rule.code.is_some() {
                        return Err(at("each rule is a value and a test, or one line of code"));
                    }
                    if matches!(
                        rule.test,
                        Some(
                            Test::Equals
                                | Test::NotEquals
                                | Test::Contains
                                | Test::MoreThan
                                | Test::LessThan
                        )
                    ) && rule.to.is_none()
                    {
                        return Err(at("say what the rule compares with"));
                    }
                }
                if paths.iter().any(|p| p.when.is_empty()) {
                    return Err(at("every path needs at least one rule"));
                }
            }
            Step::ForEach {
                items, concurrency, ..
            } => {
                if items.trim().is_empty() {
                    return Err(at("say which list it goes through"));
                }
                if concurrency.is_some_and(|c| !(1..=8).contains(&c)) {
                    return Err(at("run 1 to 8 items at once"));
                }
            }
            Step::Search { query, limit, .. } => {
                if query.trim().is_empty() {
                    return Err(at("write what it searches for"));
                }
                if limit.is_some_and(|l| !(1..=20).contains(&l)) {
                    return Err(at("find 1 to 20 passages"));
                }
            }
            Step::Http { method, url, .. } => {
                if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method.as_str()) {
                    return Err(at("use GET, POST, PUT, PATCH or DELETE"));
                }
                if url.trim().is_empty() {
                    return Err(at("give it a URL"));
                }
            }
            Step::Code { code, .. } => {
                if code.trim().is_empty() || code.len() > 20_000 {
                    return Err(at("write up to 20,000 characters of code"));
                }
            }
            Step::CopyFiles { from, to, .. } => {
                if !names_a_place(from) {
                    return Err(at("say what it copies"));
                }
                if !names_a_place(to) {
                    return Err(at("choose the folder it copies to"));
                }
            }
            Step::ListFolder { folder, .. } => {
                if !names_a_place(folder) {
                    return Err(at("choose the folder it lists"));
                }
            }
            Step::ReadFile { file, .. } => {
                if !names_a_place(file) {
                    return Err(at("choose the file it reads"));
                }
            }
            Step::WriteFile { folder, name, .. } => {
                if !names_a_place(folder) {
                    return Err(at("choose the folder it writes to"));
                }
                if name.trim().is_empty() {
                    return Err(at("give the file a name"));
                }
            }
            Step::Response { .. } => {}
        }
        for list in step.children() {
            check(list, depth + 1, ids, count)?;
        }
    }
    Ok(())
}

/// The inputs a run was given, checked against the app's fields.
pub fn inputs(definition: &Definition, given: &Value) -> Result<Value, String> {
    let given = match given {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err("Send the inputs as a JSON object".into()),
    };
    if let Some(extra) = given
        .keys()
        .find(|k| !definition.inputs.iter().any(|f| &f.name == *k))
    {
        return Err(format!("This app has no input called “{extra}”"));
    }
    let mut out = Map::new();
    for f in &definition.inputs {
        match given.get(&f.name) {
            None | Some(Value::Null) if f.required => {
                return Err(format!("The input “{}” is required", f.name))
            }
            None | Some(Value::Null) => {
                out.insert(f.name.clone(), Value::Null);
            }
            Some(v) if matches!(f.kind, Kind::File | Kind::Folder) => {
                let folder = f.kind == Kind::Folder;
                let spot = if folder {
                    Spot::folder(v)
                } else {
                    Spot::read(v)
                }
                .map_err(|e| format!("The input “{}”: {e}", f.name))?;
                if !folder && spot.path.ends_with('/') {
                    return Err(format!(
                        "The input “{}” must be a file, not a folder",
                        f.name
                    ));
                }
                let mut value = spot.json();
                if let Some(name) = v["name"].as_str() {
                    value["name"] = json!(name.chars().take(256).collect::<String>());
                }
                out.insert(f.name.clone(), value);
            }
            Some(v) => {
                let ok = match f.kind {
                    Kind::Text => v.is_string(),
                    Kind::Number => v.is_number(),
                    Kind::Boolean => v.is_boolean(),
                    Kind::Json | Kind::File | Kind::Folder => true,
                };
                if !ok {
                    return Err(format!(
                        "The input “{}” must be {}",
                        f.name,
                        match f.kind {
                            Kind::Text => "text",
                            Kind::Number => "a number",
                            Kind::Boolean => "true or false",
                            Kind::Json | Kind::File | Kind::Folder => "JSON",
                        }
                    ));
                }
                out.insert(f.name.clone(), v.clone());
            }
        }
    }
    Ok(Value::Object(out))
}

// ---- References ----

/// The value below this one at a dotted path such as `0.content`.
fn walk<'v, 'p>(value: &'v Value, path: impl Iterator<Item = &'p str>) -> Option<&'v Value> {
    let mut at = value;
    for part in path {
        at = match at {
            Value::Object(m) => m.get(part)?,
            Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(at)
}

/// What a step's references read.
pub trait View {
    /// The value at a dotted path such as `steps.search.0.content`, or null.
    fn look(&self, path: &str) -> Cow<'_, Value>;
    /// About how much memory a copy of that value takes.
    fn weight(&self, path: &str) -> usize {
        weigh(&self.look(path))
    }
}

/// A text's parts: as it stands, or a reference's path.
pub(super) enum Piece<'t> {
    Text(&'t str),
    Reference(&'t str),
}
pub(super) fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = vec![];
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let Some(end) = rest[start + 2..].find("}}") else {
            break;
        };
        out.push(Piece::Text(&rest[..start]));
        out.push(Piece::Reference(&rest[start + 2..start + 2 + end]));
        rest = &rest[start + 2 + end + 2..];
    }
    out.push(Piece::Text(rest));
    out
}
/// The path of a text that is only a reference.
pub(super) fn lone(text: &str) -> Option<&str> {
    text.trim()
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
        .filter(|s| !s.contains("{{") && !s.contains("}}"))
        .map(str::trim)
}

fn as_text(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s) => Cow::Borrowed(s),
        Value::Null => Cow::Borrowed(""),
        other => Cow::Owned(other.to_string()),
    }
}
/// A string with its references filled in: a lone reference keeps its value.
pub fn fill(text: &str, view: &impl View) -> Value {
    match lone(text) {
        Some(path) => view.look(path).into_owned(),
        None => Value::String(fill_text(text, view)),
    }
}
pub fn fill_text(text: &str, view: &impl View) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in pieces(text) {
        match piece {
            Piece::Text(text) => out.push_str(text),
            Piece::Reference(path) => out.push_str(&as_text(&view.look(path))),
        }
    }
    out
}
/// About how much a text takes once its references are filled in.
fn filled_weight(text: &str, view: &impl View) -> usize {
    pieces(text)
        .iter()
        .map(|piece| match piece {
            Piece::Text(text) => text.len(),
            Piece::Reference(path) => view.weight(path),
        })
        .sum()
}
/// Any JSON with its strings filled in.
pub fn fill_value(value: &Value, view: &impl View) -> Value {
    match value {
        Value::String(s) => fill(s, view),
        Value::Array(a) => Value::Array(a.iter().map(|v| fill_value(v, view)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), fill_value(v, view)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
/// Whether a plain rule holds.
pub fn test(value: &Value, test: Test, to: &str) -> bool {
    match test {
        Test::IsEmpty => empty(value),
        Test::NotEmpty => !empty(value),
        Test::Equals => as_text(value) == to,
        Test::NotEquals => as_text(value) != to,
        Test::Contains => match value {
            Value::Array(a) => a.iter().any(|v| as_text(v) == to),
            other => as_text(other).to_lowercase().contains(&to.to_lowercase()),
        },
        Test::MoreThan | Test::LessThan => {
            let len = |v: &Value| match v {
                Value::Array(a) => Some(a.len() as f64),
                other => number(other),
            };
            match (len(value), to.trim().parse::<f64>().ok()) {
                (Some(a), Some(b)) if test == Test::MoreThan => a > b,
                (Some(a), Some(b)) => a < b,
                _ => false,
            }
        }
    }
}

// ---- Running ----

/// A value inside something held, without a copy of it.
#[derive(Clone)]
struct Part {
    of: Arc<Held>,
    path: Vec<String>,
}
impl Part {
    fn get(&self) -> &Value {
        walk(&self.of.value, self.path.iter().map(String::as_str)).unwrap_or(&Value::Null)
    }
    fn below<'p>(&self, path: impl Iterator<Item = &'p str>) -> Self {
        let mut part = self.clone();
        part.path.extend(path.map(str::to_owned));
        part
    }
}

/// What the steps so far have made, as a step sees it. Copies share what is in it.
#[derive(Clone)]
struct Scope {
    inputs: Arc<Held>,
    steps: BTreeMap<String, Arc<Held>>,
    /// The item of the loop these steps are in, and its number.
    item: Option<Part>,
    index: Option<usize>,
    /// Where in the run these steps are, such as "each[3]/", ahead of a step's id.
    at: String,
}
impl Scope {
    /// The value a reference names, shared rather than copied; none for all the steps
    /// together, the index and what is not there.
    fn part(&self, path: &str) -> Option<Part> {
        let mut path = path.trim().split('.');
        match path.next()? {
            "inputs" => Some(Part {
                of: self.inputs.clone(),
                path: path.map(str::to_owned).collect(),
            }),
            "steps" => Some(Part {
                of: self.steps.get(path.next()?)?.clone(),
                path: path.map(str::to_owned).collect(),
            }),
            "item" => Some(self.item.as_ref()?.below(path)),
            _ => None,
        }
    }
    /// About how much everything a step can see takes.
    fn bytes(&self) -> usize {
        self.inputs.bytes()
            + self.steps.values().map(|s| s.bytes()).sum::<usize>()
            + self.item.as_ref().map_or(0, |i| weigh(i.get()))
    }
}
impl View for Scope {
    fn look(&self, path: &str) -> Cow<'_, Value> {
        let mut path = path.trim().split('.');
        let found = match path.next().unwrap_or_default() {
            "inputs" => walk(&self.inputs.value, path),
            "steps" => match path.next() {
                Some(id) => self.steps.get(id).and_then(|s| walk(&s.value, path)),
                None => {
                    let all = self.steps.iter();
                    return Cow::Owned(all.map(|(id, s)| (id.clone(), s.value.clone())).collect());
                }
            },
            "item" => self.item.as_ref().and_then(|i| walk(i.get(), path)),
            "index" if path.next().is_none() => return Cow::Owned(json!(self.index)),
            _ => None,
        };
        found.map_or(Cow::Owned(Value::Null), Cow::Borrowed)
    }
    fn weight(&self, path: &str) -> usize {
        match path.trim() {
            "steps" => self.steps.values().map(|s| s.bytes()).sum(),
            path => weigh(&self.look(path)),
        }
    }
}
/// As a step's code gets it.
impl Serialize for Scope {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        struct Steps<'a>(&'a BTreeMap<String, Arc<Held>>);
        impl Serialize for Steps<'_> {
            fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
                out.collect_map(self.0.iter().map(|(id, s)| (id, &s.value)))
            }
        }
        let mut map = out.serialize_map(Some(4))?;
        map.serialize_entry("inputs", &self.inputs.value)?;
        map.serialize_entry("steps", &Steps(&self.steps))?;
        map.serialize_entry("item", &self.item.as_ref().map(Part::get))?;
        map.serialize_entry("index", &self.index)?;
        map.end()
    }
}

enum Flow {
    Next(Arc<Held>),
    Respond(Arc<Held>),
}
/// What one step came to: something new, or how the steps inside it went.
enum Gave {
    Next(Value),
    Respond(Value),
    Went(Flow),
}

pub struct Run<'a> {
    pub state: &'a AppState,
    /// Whose models, knowledge and allowance the run uses.
    pub user: Identity,
    /// The collections a Search step with none of its own searches.
    pub collections: Vec<Uuid>,
    pub trace: Mutex<Vec<Value>>,
    /// Steps taken so far.
    pub taken: AtomicUsize,
    /// How much of what its steps gave the run holds.
    pub room: Room,
    /// Set for a run that lasts: where it keeps what its steps gave.
    pub hold: Option<Hold>,
    /// Set for a call with a key: the only folders on Globus its steps work in.
    pub within: Option<Vec<Spot>>,
}

impl Run<'_> {
    /// Runs the app: what its Response returned, or, with none, the last step's output.
    pub async fn go(&self, definition: &Definition, inputs: Value) -> Result<Arc<Held>, String> {
        let bytes = weigh(&inputs);
        let mut scope = Scope {
            inputs: match self.room.keep(bytes) {
                Ok(share) => Held::new(inputs, share),
                // The request's size has bounded them already.
                Err(_) => Held::free(inputs),
            },
            steps: BTreeMap::new(),
            item: None,
            index: None,
            at: String::new(),
        };
        match self.steps(&definition.steps, &mut scope).await? {
            Flow::Next(v) | Flow::Respond(v) => Ok(v),
        }
    }

    /// Room to keep or to send something, waiting a while for what others here hold.
    async fn make_room(
        &self,
        step: &Step,
        take: impl Fn(&Room) -> Result<Share, Full> + Send,
    ) -> Result<Share, String> {
        let most = match self.hold {
            Some(_) => ROOM_WAIT,
            None => ROOM_WAIT_SHORT,
        };
        let mut since: Option<Instant> = None;
        loop {
            match take(&self.room) {
                Ok(share) => {
                    if since.is_some() {
                        self.on(step, json!({})).await;
                    }
                    return Ok(share);
                }
                Err(Full::Run) => {
                    return Err(format!(
                        "what the steps gave comes to more than {} MB, the most a run holds at once. Give it fewer or smaller files, or let the steps of a For each pass on only what the later ones need",
                        room::RUN_BYTES / (1024 * 1024)
                    ))
                }
                Err(Full::Replica) => {
                    if since.is_none() {
                        let waiting =
                            "the runs of apps under way hold as much as Chat gives them";
                        self.on(step, json!({"waiting": waiting})).await;
                    }
                    if since.get_or_insert_with(Instant::now).elapsed() >= most {
                        return Err("the runs of apps under way hold as much as Chat gives them. Try again shortly".into());
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }
    async fn keep(&self, step: &Step, value: Value) -> Result<Arc<Held>, String> {
        let bytes = weigh(&value);
        let share = self.make_room(step, |room| room.keep(bytes)).await?;
        Ok(Held::new(value, share))
    }

    /// One list of steps. A Response, however deep in branches, ends the list it is in
    /// and every list around it up to the run, or inside For each up to the item, whose
    /// result it is.
    fn steps<'s>(
        &'s self,
        list: &'s [Step],
        scope: &'s mut Scope,
    ) -> BoxFuture<'s, Result<Flow, String>> {
        Box::pin(async move {
            let mut last = Held::free(Value::Null);
            for step in list {
                if self.taken.fetch_add(1, Ordering::Relaxed) >= MAX_RUN_STEPS {
                    return Err(format!("The run took more than {MAX_RUN_STEPS} steps"));
                }
                let place = format!("{}{}", scope.at, step.id());
                let started = Instant::now();
                let named = |e: String| format!("{}: {e}", step.name());
                // Finished before the run was taken up again.
                if let Some(value) = self.kept(&place).await? {
                    let value = self.keep(step, value).await.map_err(named)?;
                    scope.steps.insert(step.id().to_owned(), value.clone());
                    last = value;
                    continue;
                }
                let outcome = self.step(step, scope).await;
                let ms = started.elapsed().as_millis() as u64;
                let (flow, path) = match outcome {
                    Ok(done) => done,
                    Err(e) => {
                        self.note(step, &place, ms, Err(&e), None);
                        return Err(named(e));
                    }
                };
                let value = match &flow {
                    Flow::Next(v) | Flow::Respond(v) => v.clone(),
                };
                let entry = self.note(step, &place, ms, Ok(&value.value), path);
                if let Some(hold) = &self.hold {
                    // A Response ends its list anyway, and works out the same again.
                    let output =
                        (!step.leads() && matches!(flow, Flow::Next(_))).then_some(&value.value);
                    hold.finished(&place, output, entry.as_ref()).await?;
                }
                scope.steps.insert(step.id().to_owned(), value.clone());
                match flow {
                    Flow::Respond(v) => return Ok(Flow::Respond(v)),
                    Flow::Next(v) => last = v,
                }
            }
            Ok(Flow::Next(last))
        })
    }

    /// What was kept at a place before the run was taken up again.
    async fn kept(&self, place: &str) -> Result<Option<Value>, String> {
        match &self.hold {
            Some(hold) => hold.output(place).await,
            None => Ok(None),
        }
    }

    /// A step's line for the trace, or nothing when the trace has it or is full.
    fn note(
        &self,
        step: &Step,
        place: &str,
        ms: u64,
        result: Result<&Value, &String>,
        path: Option<String>,
    ) -> Option<Value> {
        // A branch walked again after a restart has its line already.
        if self.hold.as_ref().is_some_and(|h| h.noted(place)) {
            return None;
        }
        // A long run keeps its first steps, and the few that failed after them.
        let most = MAX_TRACE + if result.is_err() { 20 } else { 0 };
        let mut trace = self.trace.lock().unwrap_or_else(|e| e.into_inner());
        if trace.len() >= most {
            return None;
        }
        let mut entry =
            json!({"id": step.id(), "type": step.kind(), "title": step.title(), "ms": ms});
        match result {
            Ok(v) => {
                entry["ok"] = json!(true);
                entry["output"] = json!(preview(v, PREVIEW_BYTES));
                if let Some(note) = step.remark(v) {
                    entry["note"] = json!(note);
                }
            }
            Err(e) => {
                entry["ok"] = json!(false);
                entry["error"] = json!(e);
            }
        }
        if let Some(path) = path {
            entry["path"] = json!(path);
        }
        trace.push(entry.clone());
        Some(entry)
    }

    /// Says on a run that lasts which step it is on.
    async fn on(&self, step: &Step, more: Value) {
        if let Some(hold) = &self.hold {
            let mut now = json!({"id": step.id(), "type": step.kind(), "title": step.name()});
            for (key, value) in more.as_object().into_iter().flatten() {
                now[key] = value.clone();
            }
            hold.on(now).await;
        }
    }

    /// Which path a branch takes: the one it took before the run was taken up again,
    /// or `choose`'s, kept.
    async fn path<F>(&self, place: &str, choose: F) -> Result<Option<usize>, String>
    where
        F: std::future::Future<Output = Result<Option<usize>, String>> + Send,
    {
        let Some(hold) = &self.hold else {
            return choose.await;
        };
        let place = format!("{place}#path");
        if let Some(kept) = hold.output(&place).await? {
            return Ok(kept.as_u64().map(|i| i as usize));
        }
        let chosen = choose.await?;
        // A number, or false for Otherwise: null would read as nothing kept.
        let kept = chosen.map_or(json!(false), |i| json!(i));
        hold.finished(&place, Some(&kept), None).await?;
        Ok(chosen)
    }

    /// Refuses a place outside the folders of the key a call was made with, wherever the
    /// place came from: an input, an earlier step or the step itself.
    fn reaches(&self, spot: &Spot) -> Result<(), String> {
        match &self.within {
            Some(folders) => spot.inside(folders),
            None => Ok(()),
        }
    }

    /// Runs a Globus step. A run that lasts follows a copy for as long as it takes,
    /// waits for the person when Globus needs them, and tries again while Globus does
    /// not answer; any other run says at once what is in the way.
    async fn globus(&self, step: &Step, place: &str, view: &Scope) -> Result<Value, String> {
        let connections = self
            .state
            .connections
            .as_ref()
            .ok_or("Globus is not set up on this server")?;
        let copy = match step {
            Step::CopyFiles {
                from,
                to,
                into,
                replace,
                ..
            } => Some(Copy::read(
                &fill_value(from, view),
                &fill_value(to, view),
                &fill_text(into, view),
                step.title(),
                replace.sync(),
            )?),
            _ => None,
        };
        if self.within.as_ref().is_some_and(Vec::is_empty) {
            return Err(
                "this key does not work on Globus. Make one with the folders it may use".into(),
            );
        }
        let mut pause = LOOK_FIRST;
        let mut needed: Option<Instant> = None;
        let mut silent: Option<Instant> = None;
        // Whether the run's page says that the copy waits for the person.
        let mut paused = false;
        self.on(step, json!({})).await;
        loop {
            // A client of its own each time, so a sign-in renewed meanwhile is used.
            let tried = match globus::client(connections, self.user.id).await {
                Ok(mut client) => match (step, &copy) {
                    (Step::CopyFiles { .. }, Some(copy)) => {
                        let Some(hold) = &self.hold else {
                            return Err("Copying files works in a run started from the app's page or its Try panel, which can wait for it".into());
                        };
                        match client.copy(hold.holder(), place, copy).await {
                            Ok(Copied::Done(value)) => Ok(value),
                            Ok(Copied::Going(task)) => {
                                if needed.take().or(silent.take()).is_some() || paused {
                                    paused = false;
                                    self.on(step, json!({})).await;
                                }
                                client.pause(&task, pause).await;
                                pause = (pause * 2).min(LOOK_LONGEST);
                                continue;
                            }
                            // On a timer alone: Globus says nothing when the person has
                            // acted, and a wake would only bring the same answer.
                            Ok(Copied::Paused(why)) => {
                                (needed, silent, paused) = (None, None, true);
                                self.on(step, json!({"paused": why})).await;
                                tokio::time::sleep(pause).await;
                                pause = (pause * 2).min(LOOK_LONGEST);
                                continue;
                            }
                            Err(trouble) => Err(trouble),
                        }
                    }
                    (Step::ListFolder { folder, ending, .. }, _) => {
                        let folder = Spot::folder(&fill_value(folder, view))?;
                        self.reaches(&folder)?;
                        client
                            .entries(&folder, fill_text(ending, view).trim())
                            .await
                    }
                    (Step::ReadFile { file, .. }, _) => {
                        let file = Spot::read(&fill_value(file, view))?;
                        self.reaches(&file)?;
                        client.contents(&file).await
                    }
                    (
                        Step::WriteFile {
                            folder,
                            name,
                            content,
                            overwrite,
                            ..
                        },
                        _,
                    ) => {
                        let folder = Spot::folder(&fill_value(folder, view))?;
                        let (name, content) = (fill_text(name, view), fill_text(content, view));
                        self.reaches(&Spot {
                            path: folder.below(&name)?,
                            collection: folder.collection.clone(),
                        })?;
                        let lasts = self.hold.is_some();
                        client
                            .save(&folder, &name, &content, *overwrite, lasts)
                            .await
                    }
                    _ => return Err("This is not a Globus step".into()),
                },
                Err(trouble) => Err(trouble),
            };
            let Trouble {
                text,
                need,
                passing,
            } = match tried {
                Ok(value) => return Ok(value),
                Err(trouble) => trouble,
            };
            let waits = self.hold.is_some()
                && match (&need, passing) {
                    (Some(_), _) => needed.get_or_insert_with(Instant::now).elapsed() < NEED_WAIT,
                    (None, true) => {
                        silent.get_or_insert_with(Instant::now).elapsed() < PASSING_WAIT
                    }
                    (None, false) => false,
                };
            if !waits {
                return Err(text);
            }
            let wait = if need.is_some() { LOOK_FIRST } else { pause };
            self.on(step, json!({"need": need, "waiting": text})).await;
            tokio::time::sleep(wait).await;
            pause = (pause * 2).min(LOOK_LONGEST);
        }
    }

    /// One step: its flow, and for a branch the path that ran.
    async fn step(&self, step: &Step, scope: &mut Scope) -> Result<(Flow, Option<String>), String> {
        let (gave, path) = self.work(step, scope).await?;
        let flow = match gave {
            Gave::Next(value) => Flow::Next(self.keep(step, value).await?),
            Gave::Respond(value) => Flow::Respond(self.keep(step, value).await?),
            Gave::Went(flow) => flow,
        };
        Ok((flow, path))
    }

    async fn work(&self, step: &Step, scope: &mut Scope) -> Result<(Gave, Option<String>), String> {
        // Weighed before it is made: a text can name something large many times over.
        let taking: usize = match step {
            Step::Code { .. } => scope.bytes(),
            _ => step.texts().iter().map(|t| filled_weight(t, scope)).sum(),
        };
        if taking > room::RUN_BYTES {
            return Err(format!(
                "it takes in more than {} MB at once",
                room::RUN_BYTES / (1024 * 1024)
            ));
        }
        // Once as the step reads it, and once as it is sent.
        let sending = self.make_room(step, |room| room.lend(2 * taking)).await?;
        let next = |v: Value| Ok((Gave::Next(v), None));
        let place = format!("{}{}", scope.at, step.id());
        if matches!(
            step,
            Step::Agent { .. } | Step::Search { .. } | Step::Http { .. }
        ) {
            self.on(step, json!({})).await;
        }
        match step {
            step if step.globus() => next(self.globus(step, &place, scope).await?),
            Step::Agent {
                model,
                instructions,
                prompt,
                json,
                ..
            } => {
                // Moved into place: the macro would copy a long text once more each time.
                let message = |role: &str, text: String| {
                    let mut message = json!({"role": role});
                    message["content"] = Value::String(text);
                    message
                };
                let mut messages = vec![];
                let system = fill_text(instructions, scope);
                if !system.trim().is_empty() {
                    messages.push(message("system", system));
                }
                messages.push(message("user", fill_text(prompt, scope)));
                let mut body = json!({"model": model, "stream": false});
                body["messages"] = Value::Array(messages);
                let gateway = self
                    .state
                    .gateway
                    .as_ref()
                    .ok_or("No gateway is connected")?;
                let reply = gateway
                    .complete(&self.user, &body, MODEL_TIMEOUT)
                    .await
                    .map_err(|e| e.1)?;
                let text = reply["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if !*json {
                    return next(Value::String(text));
                }
                let bare = text
                    .trim_start_matches("```json")
                    .trim_start_matches("```")
                    .trim_end_matches("```")
                    .trim();
                next(
                    serde_json::from_str(bare)
                        .map_err(|_| "The model's reply wasn't JSON".to_string())?,
                )
            }
            Step::Decide {
                model,
                question,
                input,
                paths,
                otherwise,
                ..
            } => {
                let mut criteria = Map::new();
                for (i, p) in paths.iter().enumerate() {
                    let text = if p.description.trim().is_empty() {
                        p.name.clone()
                    } else {
                        format!("{}: {}", p.name, p.description)
                    };
                    criteria.insert(format!("p{i:02}"), json!(text));
                }
                criteria.insert("other".into(), json!("None of these"));
                let ask = if question.trim().is_empty() {
                    "Which of these fits best?".to_owned()
                } else {
                    fill_text(question, scope)
                };
                let body = json!({
                    "state": {"input": fill_text(input, scope)},
                    "questions": {"path": {"type": "choice", "instructions": ask, "criteria": criteria}},
                    "model": model,
                    "on_no_answer": "low_confidence",
                });
                let gateway = self
                    .state
                    .gateway
                    .as_ref()
                    .ok_or("No gateway is connected")?;
                let picked = self
                    .path(&place, async {
                        let answer = gateway
                            .verdicts(&self.user, &body, MODEL_TIMEOUT)
                            .await
                            .map_err(|e| e.1)?;
                        Ok(answer["verdicts"]["path"]["value"]
                            .as_str()
                            .and_then(|v| v.strip_prefix('p'))
                            .and_then(|i| i.parse::<usize>().ok()))
                    })
                    .await?;
                let (name, list) = match picked.and_then(|i| paths.get(i)) {
                    Some(p) => (p.name.clone(), &p.steps),
                    None => ("Otherwise".to_owned(), otherwise),
                };
                drop(sending);
                let flow = self.steps(list, scope).await?;
                Ok((Gave::Went(flow), Some(name)))
            }
            Step::If {
                paths, otherwise, ..
            } => {
                let chosen = self
                    .path(&place, async {
                        let mut chosen = None;
                        'paths: for (i, p) in paths.iter().enumerate() {
                            for rule in &p.when {
                                let holds = match (&rule.code, &rule.value, rule.test) {
                                    (Some(code), _, _) => {
                                        let _sending = self
                                            .make_room(step, |room| room.lend(2 * scope.bytes()))
                                            .await?;
                                        code::holds(code.clone(), scope.clone()).await?
                                    }
                                    (None, Some(value), Some(t)) => {
                                        let value = match lone(value) {
                                            Some(path) => scope.look(path),
                                            None => Cow::Owned(fill(value, scope)),
                                        };
                                        let to = rule.to.as_deref().unwrap_or_default();
                                        test(&value, t, &fill_text(to, scope))
                                    }
                                    _ => false,
                                };
                                if !holds {
                                    continue 'paths;
                                }
                            }
                            chosen = Some(i);
                            break;
                        }
                        Ok(chosen)
                    })
                    .await?;
                let (name, list) = match chosen {
                    Some(i) if i < paths.len() => (format!("Path {}", i + 1), &paths[i].steps),
                    _ => ("Otherwise".to_owned(), otherwise),
                };
                drop(sending);
                let flow = self.steps(list, scope).await?;
                Ok((Gave::Went(flow), Some(name)))
            }
            Step::ForEach {
                items,
                steps,
                concurrency,
                ..
            } => {
                drop(sending);
                let not_a_list = || "its items aren't a list".to_owned();
                let path = lone(items).ok_or_else(not_a_list)?;
                let list = match scope.part(path) {
                    Some(list) => list,
                    // Every step's output together is not a list; what is not there is
                    // an empty one.
                    None if path == "steps" => return Err(not_a_list()),
                    None => Part {
                        of: Held::free(Value::Null),
                        path: vec![],
                    },
                };
                let count = match list.get() {
                    Value::Array(a) => a.len(),
                    Value::Null => 0,
                    _ => return Err(not_a_list()),
                };
                if count > MAX_ITEMS {
                    return Err(format!("it got {count} items; the most is {MAX_ITEMS}"));
                }
                // An item of one plain step has kept its result with that step.
                let keeps = !matches!(steps.as_slice(), [one] if one.stands_alone());
                let (base, list, place) = (&*scope, &list, &place);
                // The first item to fail ends the loop; the items after it are not run.
                let mut results: Vec<(usize, Arc<Held>)> = stream::iter(0..count)
                    .map(|i| async move {
                        let here = format!("{place}[{i}]");
                        if let Some(value) = self.kept(&here).await? {
                            return Ok((i, self.keep(step, value).await?));
                        }
                        let mut each = base.clone();
                        each.item = Some(list.below([i.to_string().as_str()].into_iter()));
                        each.index = Some(i);
                        each.at = format!("{here}/");
                        let result = match self.steps(steps, &mut each).await? {
                            Flow::Next(v) | Flow::Respond(v) => v,
                        };
                        if let Some(hold) = self.hold.as_ref().filter(|_| keeps) {
                            hold.item(&here, &result.value).await?;
                        }
                        Ok::<_, String>((i, result))
                    })
                    // As they end, so that one which fails ends the loop at once and
                    // does not wait for a long copy before it.
                    .buffer_unordered(concurrency.unwrap_or(4) as usize)
                    .try_collect()
                    .await?;
                results.sort_unstable_by_key(|(i, _)| *i);
                let results = results.into_iter().map(|(_, result)| result).collect();
                Ok((Gave::Went(Flow::Next(Held::list(results))), None))
            }
            Step::Search {
                collections,
                query,
                limit,
                ..
            } => {
                let knowledge = self
                    .state
                    .knowledge
                    .as_ref()
                    .ok_or("Knowledge isn't set up here")?;
                let gateway = self
                    .state
                    .gateway
                    .as_ref()
                    .ok_or("No gateway is connected")?;
                let from = if collections.is_empty() {
                    &self.collections
                } else {
                    collections
                };
                let hits = knowledge
                    .search(
                        gateway,
                        &self.user,
                        from,
                        &fill_text(query, scope),
                        limit.unwrap_or(8) as usize,
                    )
                    .await
                    .map_err(|e| e.1)?;
                next(Value::Array(
                    hits.iter()
                        .map(|h| json!({"name": h.name, "page": h.page, "section": h.section, "content": h.content}))
                        .collect(),
                ))
            }
            Step::Http {
                method,
                url,
                headers,
                body,
                ..
            } => {
                let url = crate::connections::mcp::check_url(&fill_text(url, scope), false)?;
                let client = crate::connections::mcp::client(false, None)
                    .map_err(|_| "Couldn't make the request".to_string())?;
                let method = reqwest::Method::from_bytes(method.as_bytes())
                    .map_err(|_| "Unknown method".to_string())?;
                let mut request = client.request(method, url).timeout(HTTP_TIMEOUT);
                for (k, v) in headers {
                    request = request.header(k.as_str(), fill_text(v, scope));
                }
                request = match body.as_ref().map(|b| fill_value(b, scope)) {
                    None | Some(Value::Null) => request,
                    Some(Value::String(s)) => request.body(s),
                    Some(other) => request.json(&other),
                };
                let mut response = request.send().await.map_err(|e| {
                    if e.is_timeout() {
                        "The server didn't answer within 30 seconds".to_string()
                    } else {
                        "Couldn't reach the server".to_string()
                    }
                })?;
                let status = response.status().as_u16();
                let is_json = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("json"));
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|_| "The answer broke off".to_string())?
                {
                    if bytes.len() + chunk.len() > HTTP_BYTES {
                        return Err("The answer was bigger than 1 MB".into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let body = if is_json {
                    serde_json::from_str(&text).unwrap_or(Value::String(text))
                } else {
                    Value::String(text)
                };
                next(json!({"status": status, "body": body}))
            }
            Step::Code { code, .. } => next(code::run(code.clone(), scope.clone()).await?),
            Step::Response { value, .. } => Ok((Gave::Respond(fill_value(value, scope)), None)),
            _ => Err("This step cannot run".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl View for Value {
        fn look(&self, path: &str) -> Cow<'_, Value> {
            walk(self, path.trim().split('.')).map_or(Cow::Owned(Value::Null), Cow::Borrowed)
        }
    }

    #[test]
    fn references_take_the_value_alone_and_text_inside_a_sentence() {
        let view = json!({"inputs": {"q": "IC50?"}, "steps": {"rows": [{"id": "S-1"}], "n": 3}});
        assert_eq!(fill("{{steps.rows}}", &view), json!([{"id": "S-1"}]));
        assert_eq!(fill(" {{ steps.n }} ", &view), json!(3));
        assert_eq!(
            fill(
                "Q: {{inputs.q}} ({{steps.n}} rows, first {{steps.rows.0.id}})",
                &view
            ),
            json!("Q: IC50? (3 rows, first S-1)")
        );
        assert_eq!(fill("{{steps.missing}}", &view), Value::Null);
        assert_eq!(fill("{{ unclosed", &view), json!("{{ unclosed"));
        assert_eq!(
            fill_value(
                &json!({"answer": "{{inputs.q}}", "rows": "{{steps.rows}}"}),
                &view
            ),
            json!({"answer": "IC50?", "rows": [{"id": "S-1"}]})
        );
    }

    #[test]
    fn rules_test_values_the_way_people_mean_them() {
        assert!(test(&json!([]), Test::IsEmpty, ""));
        assert!(test(&json!("  "), Test::IsEmpty, ""));
        assert!(test(&json!("Please, URGENT"), Test::Contains, "urgent"));
        assert!(test(&json!(["a", "b"]), Test::Contains, "b"));
        assert!(test(&json!([1, 2, 3]), Test::MoreThan, "2"));
        assert!(test(&json!("10"), Test::LessThan, "11"));
        assert!(test(&json!(5), Test::Equals, "5"));
        assert!(!test(&json!("x"), Test::MoreThan, "1"));
    }

    #[test]
    fn a_definition_is_checked_before_it_is_saved_and_inputs_before_a_run() {
        let good: Definition = serde_json::from_value(json!({
            "inputs": [{"name": "question", "required": true}, {"name": "limit", "type": "number"}],
            "steps": [
                {"type": "if", "id": "check", "paths": [{"when": [{"value": "{{inputs.question}}", "test": "is_empty"}], "steps": [{"type": "response", "id": "nothing", "value": "Ask something"}]}]},
                {"type": "code", "id": "shape", "code": "return 1;"}
            ]
        }))
        .unwrap();
        good.validate().unwrap();
        assert_eq!(
            inputs(&good, &json!({"question": "Hi"})).unwrap(),
            json!({"question": "Hi", "limit": null})
        );
        assert!(inputs(&good, &json!({})).unwrap_err().contains("required"));
        assert!(inputs(&good, &json!({"question": "Hi", "limit": "3"}))
            .unwrap_err()
            .contains("number"));
        assert!(inputs(&good, &json!({"question": "Hi", "other": 1}))
            .unwrap_err()
            .contains("no input"));
        let bad = |steps: Value| {
            serde_json::from_value::<Definition>(json!({"steps": steps}))
                .map_err(|e| e.to_string())
                .and_then(|d| d.validate())
                .unwrap_err()
        };
        assert!(bad(json!([{"type": "code", "id": "a", "code": "1"}, {"type": "code", "id": "a", "code": "2"}])).contains("Two steps"));
        assert!(bad(json!([{"type": "code", "id": "A", "code": "1"}])).contains("lowercase"));
        assert!(
            bad(json!([{"type": "code", "id": "a", "code": "1", "extra": true}]))
                .contains("unknown field")
        );
        assert!(bad(json!([{"type": "shell", "id": "a"}])).contains("unknown variant"));
        assert!(bad(json!([{"type": "if", "id": "a", "paths": [{"when": [{"value": "{{x}}", "test": "equals"}]}]}])).contains("compares with"));
        let deep = json!([{"type": "for_each", "id": "a", "items": "{{x}}", "steps": [{"type": "for_each", "id": "b", "items": "{{x}}", "steps": [{"type": "for_each", "id": "c", "items": "{{x}}", "steps": [{"type": "for_each", "id": "d", "items": "{{x}}", "steps": [{"type": "for_each", "id": "e", "items": "{{x}}", "steps": [{"type": "code", "id": "f", "code": "1"}]}]}]}]}]}]);
        assert!(bad(deep).contains("nested"));
    }
}
