//! What an app does on Globus beyond the places the person picks, for its page to say
//! before they run it: the files and folders its steps name themselves, and everything
//! it writes, with what it replaces there.
use super::engine::{lone, Definition, Kind, Replace, Step};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

struct Known<'d> {
    /// Inputs that are a file or folder the person picks.
    picked: HashSet<&'d str>,
    /// The Globus steps so far, by their id.
    given: HashMap<&'d str, Given<'d>>,
}

/// What an earlier Globus step gives the steps after it.
#[derive(Clone, Copy)]
struct Given<'d> {
    name: &'d str,
    /// Whether the files come from a place the person picked, and the folder a copy
    /// put them in, which has other files too.
    files: bool,
    folder: bool,
}

/// Where a step's place comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum From<'d> {
    /// The person picks it as this input.
    Input(&'d str),
    /// An earlier Globus step of this name gave it; `picked` when it led there from a
    /// place the person picked.
    Step { name: &'d str, picked: bool },
    /// The app names it, or works it out.
    App,
}
impl From<'_> {
    /// Whether the person knows of it: they picked it, or what holds it.
    fn picked(self) -> bool {
        matches!(self, From::Input(_) | From::Step { picked: true, .. })
    }
}

impl<'d> Known<'d> {
    /// `item` is where the item of the loop around the step comes from.
    fn from(&self, place: Option<&'d str>, item: From<'d>) -> From<'d> {
        let Some(path) = place.and_then(lone) else {
            return From::App;
        };
        match path.split('.').collect::<Vec<_>>()[..] {
            ["inputs", name] if self.picked.contains(name) => From::Input(name),
            ["steps", id, ref rest @ ..] => self.given.get(id).map_or(From::App, |given| {
                let folder = rest.first() == Some(&"folder");
                From::Step {
                    name: given.name,
                    picked: if folder { given.folder } else { given.files },
                }
            }),
            ["item", ..] => item,
            _ => From::App,
        }
    }

    fn list(&mut self, steps: &'d [Step], item: From<'d>, out: &mut Vec<Value>) {
        for step in steps {
            // What it only reads is told when the app chose it; what it changes, always.
            let mut tell = |does: &str, place: &'d Value, more: Value| {
                let from = self.from(place.as_str(), item);
                if more.is_null() && from.picked() {
                    return true;
                }
                let mut told = json!({"step": step.name(), "does": does});
                match from {
                    From::Input(name) => told["input"] = json!(name),
                    From::Step { name, .. } => told["from"] = json!(name),
                    From::App => told["place"] = place.clone(),
                }
                for (key, value) in more.as_object().into_iter().flatten() {
                    told[key] = value.clone();
                }
                out.push(told);
                from.picked()
            };
            // Whether the files the step gives, and their folder, are the person's pick.
            let gives = match step {
                Step::ListFolder { folder, .. } => {
                    let picked = tell("list", folder, Value::Null);
                    Some((picked, picked))
                }
                Step::ReadFile { file, .. } => {
                    tell("read", file, Value::Null);
                    None
                }
                Step::CopyFiles {
                    from,
                    to,
                    into,
                    replace,
                    ..
                } => {
                    let from = match from {
                        Value::Array(list) => list.as_slice(),
                        one => std::slice::from_ref(one),
                    };
                    let mut files = true;
                    for one in from {
                        files &= tell("copy_from", one, Value::Null);
                    }
                    let replaces = match replace {
                        Replace::Different => "different",
                        Replace::Newer => "older",
                    };
                    let more = json!({"name": into.trim(), "replaces": replaces});
                    Some((files, tell("copy_to", to, more)))
                }
                Step::WriteFile {
                    folder,
                    name,
                    overwrite,
                    ..
                } => {
                    tell(
                        "write",
                        folder,
                        json!({"name": name.trim(), "replaces": if *overwrite { "any" } else { "none" }}),
                    );
                    // The file it wrote itself.
                    Some((true, true))
                }
                _ => None,
            };
            if let Some((files, folder)) = gives {
                let name = step.name();
                let given = Given {
                    name,
                    files,
                    folder,
                };
                self.given.insert(step.id(), given);
            }
            let item = match step {
                Step::ForEach { items, .. } => self.from(Some(items), item),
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
    let mut known = Known {
        picked: definition
            .inputs
            .iter()
            .filter(|f| matches!(f.kind, Kind::File | Kind::Folder))
            .map(|f| f.name.as_str())
            .collect(),
        given: HashMap::new(),
    };
    let mut out = vec![];
    known.list(&definition.steps, From::App, &mut out);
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
                {"step": "after", "does": "read", "from": "copy"},
                {"step": "write", "does": "write", "from": "copy", "name": "result.md", "replaces": "any"}
            ])
        );
    }

    #[test]
    fn reading_what_a_folder_of_the_apps_holds_is_told_and_what_the_persons_holds_is_not() {
        let own = json!({"collection": "c1", "path": "/home/.ssh/"});
        let told_for = |folder: Value| {
            let definition: Definition = serde_json::from_value(json!({
                "inputs": [{"name": "data", "type": "folder"}],
                "steps": [
                    {"type": "list_folder", "id": "list", "title": "Look around", "folder": folder},
                    {"type": "for_each", "id": "each", "items": "{{steps.list}}", "steps": [
                        {"type": "read_file", "id": "read", "file": "{{item}}"}
                    ]},
                    {"type": "copy_files", "id": "copy", "from": "{{steps.list}}", "to": "{{inputs.data}}"},
                    {"type": "list_folder", "id": "again", "folder": "{{steps.copy.folder}}"}
                ]
            }))
            .unwrap();
            told(&definition)
        };
        let copied = json!({"step": "copy", "does": "copy_to", "input": "data", "name": "", "replaces": "different"});
        assert_eq!(told_for(json!("{{inputs.data}}")), vec![copied.clone()]);
        assert_eq!(
            told_for(own.clone()),
            vec![
                json!({"step": "Look around", "does": "list", "place": own}),
                json!({"step": "read", "does": "read", "from": "Look around"}),
                json!({"step": "copy", "does": "copy_from", "from": "Look around"}),
                copied
            ]
        );
    }
}
