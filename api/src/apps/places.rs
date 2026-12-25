//! What an app does on Globus beyond the places the person picks, for its page to say
//! before they run it: the files and folders its steps name themselves, and everything
//! it writes, with what it replaces there.
use super::engine::{lone, Definition, Kind, Replace, Step};
use serde_json::{json, Value};
use std::collections::HashSet;

struct Known<'d> {
    /// Inputs that are a file or folder the person picks.
    picked: HashSet<&'d str>,
    /// Steps that work on Globus: what they gave comes from places already told.
    globus: HashSet<&'d str>,
}

/// Where a step's place comes from.
#[derive(Debug, PartialEq)]
enum From<'d> {
    /// The person picks it as this input.
    Input(&'d str),
    /// An earlier Globus step gave it.
    Step,
    /// The app names it, or works it out.
    App,
}

impl<'d> Known<'d> {
    fn from(&self, place: &'d Value, item: bool) -> From<'d> {
        let Some(path) = place.as_str().and_then(lone) else {
            return From::App;
        };
        match path.split('.').collect::<Vec<_>>()[..] {
            ["inputs", name] if self.picked.contains(name) => From::Input(name),
            ["steps", id, ..] if self.globus.contains(id) => From::Step,
            ["item", ..] if item => From::Step,
            _ => From::App,
        }
    }

    fn list(&self, steps: &'d [Step], item: bool, out: &mut Vec<Value>) {
        for step in steps {
            // What it only reads is told when the app chose it; what it changes, always.
            let mut tell = |does: &str, place: &'d Value, more: Value| {
                let from = self.from(place, item);
                if more.is_null() && from != From::App {
                    return;
                }
                let mut told = json!({"step": step.name(), "does": does});
                match from {
                    From::Input(name) => told["input"] = json!(name),
                    From::Step => {}
                    From::App => told["place"] = place.clone(),
                }
                for (key, value) in more.as_object().into_iter().flatten() {
                    told[key] = value.clone();
                }
                out.push(told);
            };
            match step {
                Step::ListFolder { folder, .. } => tell("list", folder, Value::Null),
                Step::ReadFile { file, .. } => tell("read", file, Value::Null),
                Step::CopyFiles {
                    from,
                    to,
                    into,
                    replace,
                    ..
                } => {
                    match from {
                        Value::Array(list) => list
                            .iter()
                            .for_each(|one| tell("copy_from", one, Value::Null)),
                        one => tell("copy_from", one, Value::Null),
                    }
                    let replaces = match replace {
                        Replace::Different => "different",
                        Replace::Newer => "older",
                    };
                    tell(
                        "copy_to",
                        to,
                        json!({"name": into.trim(), "replaces": replaces}),
                    );
                }
                Step::WriteFile {
                    folder,
                    name,
                    overwrite,
                    ..
                } => tell(
                    "write",
                    folder,
                    json!({"name": name.trim(), "replaces": if *overwrite { "any" } else { "none" }}),
                ),
                _ => {}
            }
            let item = match step {
                Step::ForEach { items, .. } => {
                    let from = lone(items).map(|path| path.split('.').collect::<Vec<_>>());
                    match from.as_deref() {
                        Some(["steps", id, ..]) => self.globus.contains(id),
                        Some(["item", ..]) => item,
                        _ => false,
                    }
                }
                _ => item,
            };
            for list in step.children() {
                self.list(list, item, out);
            }
        }
    }
}

/// What the app's Globus steps read and write, in the order they come.
pub fn told(definition: &Definition) -> Vec<Value> {
    fn globus<'d>(steps: &'d [Step], out: &mut HashSet<&'d str>) {
        for step in steps {
            if step.globus() {
                out.insert(step.id());
            }
            step.children().into_iter().for_each(|s| globus(s, out));
        }
    }
    let mut known = Known {
        picked: definition
            .inputs
            .iter()
            .filter(|f| matches!(f.kind, Kind::File | Kind::Folder))
            .map(|f| f.name.as_str())
            .collect(),
        globus: HashSet::new(),
    };
    globus(&definition.steps, &mut known.globus);
    let mut out = vec![];
    known.list(&definition.steps, false, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_the_person_does_not_pick_and_everything_written_are_told() {
        let keys = json!({"collection": "c1", "path": "/home/.ssh/config", "name": "Cluster"});
        let mixed = json!({"collection": "c1", "path": "/out/{{inputs.sample}}/"});
        let definition: Definition = serde_json::from_value(json!({
            "inputs": [{"name": "data", "type": "folder"}, {"name": "sample"}, {"name": "extra", "type": "json"}],
            "steps": [
                {"type": "list_folder", "id": "list", "folder": "{{inputs.data}}"},
                {"type": "for_each", "id": "each", "items": "{{steps.list}}", "steps": [
                    {"type": "read_file", "id": "one", "file": "{{item}}"},
                    {"type": "if", "id": "which", "paths": [{"when": [{"code": "true"}], "steps": [
                        {"type": "read_file", "id": "hidden", "title": "Settings", "file": keys}
                    ]}], "otherwise": [{"type": "list_folder", "id": "other", "folder": mixed}]}
                ]},
                {"type": "for_each", "id": "given", "items": "{{inputs.extra}}", "steps": [
                    {"type": "read_file", "id": "two", "file": "{{item}}"}
                ]},
                {"type": "copy_files", "id": "copy", "from": ["{{inputs.data}}", keys], "to": "{{inputs.data}}", "into": "{{inputs.sample}}"},
                {"type": "read_file", "id": "after", "file": "{{steps.copy}}"},
                {"type": "write_file", "id": "write", "folder": "{{steps.copy.folder}}", "name": "result.md", "content": "", "overwrite": true}
            ]
        }))
        .unwrap();
        assert_eq!(
            Value::Array(told(&definition)),
            json!([
                {"step": "Settings", "does": "read", "place": keys},
                {"step": "other", "does": "list", "place": mixed},
                {"step": "two", "does": "read", "place": "{{item}}"},
                {"step": "copy", "does": "copy_from", "place": keys},
                {"step": "copy", "does": "copy_to", "input": "data", "name": "{{inputs.sample}}", "replaces": "different"},
                {"step": "write", "does": "write", "name": "result.md", "replaces": "any"}
            ])
        );
    }
}
