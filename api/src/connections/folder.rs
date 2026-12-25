//! Folder connections: a folder on the person's own computer, opened in their
//! browser. Chat never touches the folder and never learns where it is, only its
//! name. Each tool call is written to `device_calls` for the browser session that
//! sent the message; one tab of that session claims it, carries it out through the
//! File System Access API (ui/lib/folders), and posts the result.
//!
//! The browser checks every path and name too, but the rules that keep secrets out
//! and changes visible are enforced here first: a call that breaks them is never
//! filed, and nobody is asked about it.
use super::device::tool;
use super::mcp::Tool;
use crate::error::ApiError;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

/// What the connections table holds as the address of a folder: there is none.
pub const URL: &str = "browser://folder";
/// Where the person adds, opens and removes folders.
pub const PAGE: &str = "Compute › Folders";
/// The tool a chat gets while the person has no folder: asks them to add one.
pub const REQUEST: &str = "request_folder";
pub const REQUEST_SHOWN: &str = "The person sees a button to add a folder from their computer. End your reply now in at most one short sentence, without repeating the reason; once they add it, their next message continues the task and you will have the folder's tools.";
pub const PATH_MAX_BYTES: usize = 4096;
pub const NAME_MAX_BYTES: usize = 255;
/// The most characters of text a search looks for.
pub const TEXT_MAX_CHARS: usize = 1000;
pub const GLOB_MAX_BYTES: usize = 256;
/// The most bytes of old_text, and of new_text, in one edit.
pub const EDIT_MAX_BYTES: usize = 64 * 1024;
pub const WRITE_MAX_BYTES: usize = 256 * 1024;
/// The most characters of the browser's note that the step line shows.
pub const NOTE_MAX_CHARS: usize = 80;
/// How long a tab's claim on a call holds without being renewed.
pub const CLAIM_LEASE_SECS: i64 = 60;
pub const REPLY_MAX_CALLS: u32 = 300;
pub const REPLY_MAX_CHANGES: u32 = 100;
pub const REPLY_MAX_WRITTEN: u64 = 20 * 1024 * 1024;
/// Deletes in one reply that may run without the card; every one after them asks.
pub const DELETES_BEFORE_ASKING: u32 = 10;
pub const READ_TOOLS: [&str; 3] = ["list", "read", "search"];
pub const LAPSED: &str = "The browser tab carrying out this change stopped answering, so it is not known whether it was made. Read the file to check before trying again.";
/// What a key in a file is shown as, to the model and on the card.
const KEY_MARK: &str = "[a key was removed here]";

// The rules below are the same as ui/lib/folders/rules.json, which the browser
// reads; a test checks that the two agree.

/// Names that are never read, searched or changed, compared after `fold`. A listing
/// shows that they exist, marked (never read).
pub const NAMES: &[&str] = &[
    ".git",
    ".env",
    ".envrc",
    ".flaskenv",
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    "credentials",
    "credentials.json",
    "credentials.toml",
    "credentials.yml",
    "credentials.yaml",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secrets.toml",
    "token",
    "kubeconfig",
    ".htpasswd",
    "shadow",
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".pgpass",
    ".git-credentials",
    ".s3cfg",
    ".boto",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];
pub const PREFIXES: &[&str] = &[".env.", ".env-", ".env_"];
pub const SUFFIXES: &[&str] = &[
    ".env",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".kdbx",
    ".ovpn",
    ".ppk",
    ".tfstate",
    ".tfstate.backup",
    ".tfvars",
    ".keytab",
    ".kubeconfig",
];
/// Private key files by name, such as id_ed25519: id_ followed by letters and digits.
pub const PATTERN: &str = "^id_[a-z0-9]+$";
/// Endings editors and people add to a copy, which says nothing about what it holds.
pub const DECORATIONS: &[&str] = &[
    ".bak", ".old", ".orig", ".swp", ".swo", ".save", ".tmp", ".copy",
];
/// Files that run or configure programs without the person running them.
pub const PROTECTED_NAMES: &[&str] = &[
    "agents.md",
    "claude.md",
    "makefile",
    "gnumakefile",
    "latexmkrc",
    "package.json",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "conftest.py",
    "tox.ini",
    "noxfile.py",
    "cmakelists.txt",
    "build.rs",
    "cargo.toml",
    "justfile",
    "taskfile.yml",
    "taskfile.yaml",
    "dockerfile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "docker-compose.override.yml",
    "docker-compose.override.yaml",
    "compose.yml",
    "compose.yaml",
    "compose.override.yml",
    "compose.override.yaml",
    "sitecustomize.py",
    "usercustomize.py",
    "rakefile",
    "jenkinsfile",
    "vagrantfile",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];
pub const PROTECTED_SUFFIXES: &[&str] = &[
    ".bat",
    ".cmd",
    ".vbs",
    ".mk",
    ".nix",
    ".desktop",
    ".pth",
    ".config.js",
    ".config.cjs",
    ".config.mjs",
    ".config.ts",
    ".config.cts",
    ".config.mts",
];
/// Files a desktop follows to somewhere else: never created, changed, moved or deleted.
pub const SHORTCUT_NAMES: &[&str] = &["desktop.ini"];
pub const SHORTCUT_SUFFIXES: &[&str] = &[".lnk", ".url", ".library-ms", ".searchconnector-ms"];
/// Characters that do not show as themselves, so a path or a card could read as
/// something else: control and format characters, line and paragraph separators,
/// variation selectors and fillers that draw nothing, blanks that are not spaces,
/// private use and U+FFFD. Sorted by first code point.
pub const INVISIBLE: &[(u32, u32)] = &[
    (0, 31),
    (127, 159),
    (173, 173),
    (847, 847),
    (1536, 1541),
    (1564, 1564),
    (1757, 1757),
    (1807, 1807),
    (2192, 2193),
    (2274, 2274),
    (4447, 4448),
    (6068, 6069),
    (6155, 6159),
    (8203, 8207),
    (8232, 8238),
    (8288, 8303),
    (10240, 10240),
    (12644, 12644),
    (57344, 63743),
    (65024, 65039),
    (65279, 65279),
    (65440, 65440),
    (65529, 65531),
    (65533, 65533),
    (69821, 69821),
    (69837, 69837),
    (78896, 78911),
    (113824, 113827),
    (119155, 119162),
    (917505, 917505),
    (917536, 917631),
    (917760, 917999),
    (983040, 1048573),
    (1048576, 1114109),
];

/// Whether the model may only read the folder, or also change it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Read,
    Change,
}

/// The connection's mode: "change" when set so, otherwise read.
pub fn mode(options: &Value) -> Mode {
    if options["mode"] == "change" {
        Mode::Change
    } else {
        Mode::Read
    }
}

/// A folder's tools: list, read and search, and in mode change also edit, write,
/// move and delete.
pub fn tools(mode: Mode) -> Vec<Tool> {
    let mut tools = vec![
        tool("list", "List folder", "Lists a folder: subfolders first, ending in /, then files with their size and the day they last changed. Every path, here and in every other tool, is relative to the top of the person's folder, uses /, and can be passed to read as it is; an empty path is the top. depth 2 or 3 also lists what is in the subfolders. .git, .env files and key files are listed with (never read) and are never read.", true, json!({
            "path":{"type":"string","description":"A folder inside it, such as chapters; empty for the top"},
            "depth":{"type":"integer","minimum":1,"maximum":3,"description":"Defaults to 1"}
        }), &[]),
        tool("read", "Read file", "Reads a text file. Each line comes back prefixed with its number, a colon and a space, like `12: text`; the prefix is not part of the file. A long file comes back in windows: the result ends by saying which offset to read next. A file over 16 MB is read only in its first megabyte. Pictures, PDFs and other files that are not text are refused. Keys in the text are shown as [a key was removed here].", true, json!({
            "path":{"type":"string","description":"Such as chapters/ch2.tex"},
            "offset":{"type":"integer","minimum":1,"description":"First line, from 1. Defaults to 1."},
            "limit":{"type":"integer","minimum":1,"maximum":2000,"description":"Number of lines. Defaults to 400."}
        }), &["path"]),
        tool("search", "Search files", "Finds plain text in the folder's text files and returns each matching line as path:line: text, at most 200. It is not a regular expression: characters such as | . * ( [ \\ are matched as themselves. glob limits the files: a glob without / matches file names at any depth, such as *.tex or *.{tex,bib}; a glob with / matches paths below path, such as chapters/**/*.md. * and ? stay within one folder, ** crosses folders. glob without text lists the matching files. Hidden folders, node_modules and Python environments are skipped.", true, json!({
            "text":{"type":"string","description":"The text to find"},
            "glob":{"type":"string","description":"Files to search, such as *.tex or *.{tex,bib}"},
            "path":{"type":"string","description":"A folder to search in; empty for the whole folder"},
            "ignore_case":{"type":"boolean","description":"Defaults to false; also applies to glob"}
        }), &[]),
    ];
    if mode == Mode::Change {
        tools.extend([
            tool("edit", "Edit file", "Replaces old_text with new_text in a text file. Copy old_text exactly from the file, without the line-number prefixes read adds; it must occur exactly once, so include enough of the lines around it. Text shown as [a key was removed here] cannot be part of old_text: edit around it. Read the file before you edit it. One edit per call.", false, json!({
                "path":{"type":"string"},
                "old_text":{"type":"string"},
                "new_text":{"type":"string","description":"Empty to remove old_text"}
            }), &["path", "old_text", "new_text"]),
            tool("write", "Write file", "Creates a text file, and any folders missing on its path. With overwrite true it replaces a whole existing file instead; without it, a file that exists is left alone. For a change inside a file, use edit.", false, json!({
                "path":{"type":"string"},
                "content":{"type":"string"},
                "overwrite":{"type":"boolean","description":"Replace the file if it exists. Defaults to false."}
            }), &["path", "content"]),
            tool("move", "Move file", "Moves or renames a file inside the folder, creating folders missing on the new path. Refused when something already has the new path. Folders themselves are not moved.", false, json!({
                "from":{"type":"string"},
                "to":{"type":"string"}
            }), &["from", "to"]),
            tool("delete", "Delete file", "Deletes a file, or an empty folder. It is deleted for good, not moved to the trash.", false, json!({
                "path":{"type":"string"}
            }), &["path"]),
        ]);
    }
    tools
}

/// The options a folder connection keeps: its mode and the folder's own name on
/// disk, which a browser tab checks the folder it opens against. `existing` is the
/// stored options when a folder is edited: its name never changes then.
pub fn clean_options(options: &Value, existing: Option<&Value>) -> Result<Value, ApiError> {
    let mode = match &options["mode"] {
        Value::Null => "read",
        Value::String(mode) if mode == "read" || mode == "change" => mode.as_str(),
        _ => return Err(ApiError::bad("The mode must be read or change")),
    };
    let folder = match existing {
        Some(existing) => existing["folder"].clone(),
        None => {
            let name = options["folder"]
                .as_str()
                .filter(|n| {
                    !n.is_empty()
                        && n.len() <= NAME_MAX_BYTES
                        && !n.chars().any(|c| c == '/' || c == '\\' || invisible(c))
                })
                .ok_or_else(|| {
                    ApiError::bad("This folder's name cannot be used: rename it on your computer, or pick another.")
                })?;
            json!(name)
        }
    };
    Ok(json!({"mode": mode, "folder": folder}))
}

/// What the model is told the folder is and what it may do there.
pub fn about(options: &Value, confirm: bool) -> String {
    let start = "a folder on the person's own computer, opened in their browser; you can list, read and search its text files";
    let end = "paths are relative to the top of the folder and use /, such as chapters/ch2.tex";
    match (mode(options), confirm) {
        (Mode::Read, _) => format!("{start}, not change them; {end}"),
        (Mode::Change, true) => format!("{start}, and edit, write, move and delete files there, each change after the person's Allow; {end}"),
        (Mode::Change, false) => format!("{start}, and edit, write, move and delete files there; {end}"),
    }
}

pub fn request_definition() -> Value {
    json!({"type":"function","function":{"name":REQUEST,
        "description":"Ask the person to add a folder from their own computer, such as a thesis, a paper or a project they keep there. Through their browser you can then list, read and search its text files, and change them if they allow it. Call it when the person wants you to work with files on their computer and they have no folder yet. Your reply ends with a button; once they add the folder, their next message continues the task with its tools.",
        "parameters":{"type":"object","properties":{
            "reason":{"type":"string","description":"Why, in one short sentence the person reads, such as \"To read the chapters of your thesis.\""},
            "name":{"type":"string","description":"A name for the folder, as the person called it, such as \"thesis\""}},
        "required":["reason"],"additionalProperties":false}}})
}

/// The card at the end of the reply that asks for a folder.
pub fn card_entry(call_id: &str, arguments: &str) -> Value {
    let args: Value = serde_json::from_str(arguments).unwrap_or(json!({}));
    let text = |key: &str, limit: usize| -> String {
        args[key]
            .as_str()
            .unwrap_or("")
            .chars()
            .filter(|c| !invisible(*c))
            .take(limit)
            .collect::<String>()
            .trim()
            .to_owned()
    };
    json!({"id":call_id,"kind":"folder-request","tool":REQUEST,"status":"asked","summary":"Asked for a folder","reason":text("reason", 240),"name":text("name", 40)})
}

/// A name as it is compared with the rules: lower case, with the compatibility
/// forms that a case-insensitive disk or a careless eye takes for ASCII letters
/// mapped onto them, so ".ＥＮＶ" or "ıd_rsa" is caught as ".env" or "id_rsa".
pub fn fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.to_lowercase().chars() {
        match c {
            '\u{FF01}'..='\u{FF5E}' => {
                folded.push(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c));
            }
            '\u{212A}' => folded.push('k'),
            '\u{017F}' => folded.push('s'),
            '\u{FB00}' => folded.push_str("ff"),
            '\u{FB01}' => folded.push_str("fi"),
            '\u{FB02}' => folded.push_str("fl"),
            '\u{FB03}' => folded.push_str("ffi"),
            '\u{FB04}' => folded.push_str("ffl"),
            '\u{FB05}' | '\u{FB06}' => folded.push_str("st"),
            'ß' => folded.push_str("ss"),
            'ı' => folded.push('i'),
            'ς' => folded.push('σ'),
            c => folded.push(c),
        }
    }
    folded.to_lowercase()
}

/// A character that does not show as itself (see `INVISIBLE`).
pub fn invisible(c: char) -> bool {
    let c = c as u32;
    INVISIBLE
        .iter()
        .any(|(low, high)| (*low..=*high).contains(&c))
}

/// The text with every invisible character written out as ⟨U+XXXX⟩, so what the
/// person and the model read is what is there.
pub fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if invisible(c) {
            out.push_str(&format!("⟨U+{:04X}⟩", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// A folded name without what editors and copies add to it: #…#, trailing ~, and an
/// ending such as .bak (vim names the swap file of x ".x.swp").
fn undecorated(folded: &str) -> String {
    let mut name = folded.to_owned();
    for _ in 0..3 {
        let before = name.clone();
        if name.len() >= 2 && name.starts_with('#') && name.ends_with('#') {
            name = name[1..name.len() - 1].to_owned();
        }
        name = name.trim_end_matches('~').to_owned();
        if let Some(decoration) = DECORATIONS.iter().find(|d| name.ends_with(*d)) {
            name.truncate(name.len() - decoration.len());
            if matches!(*decoration, ".swp" | ".swo" | ".save") && name.starts_with('.') {
                name.remove(0);
            }
        }
        if name == before {
            break;
        }
    }
    name
}

/// Whether a name matches `PATTERN`: id_ followed by lower-case letters and digits.
fn key_file(name: &str) -> bool {
    name.strip_prefix("id_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    })
}

/// Whether one path component is a file or folder that is never read or changed:
/// .git, .env files, and key and credential files, also as an editor's backup.
pub fn never_read(name: &str) -> bool {
    let folded = fold(name);
    [undecorated(&folded), folded].iter().any(|f| {
        NAMES.contains(&f.as_str())
            || PREFIXES.iter().any(|p| f.starts_with(p))
            || SUFFIXES.iter().any(|s| f.ends_with(s))
            || key_file(f)
    })
}

/// Whether a change to this normalised path always asks: hidden files and folders,
/// and files that run or configure programs without the person running them.
pub fn protected(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let last = fold(path.rsplit('/').next().unwrap_or(path));
    path.split('/').any(|part| part.starts_with('.'))
        || PROTECTED_NAMES.contains(&last.as_str())
        || PROTECTED_SUFFIXES.iter().any(|s| last.ends_with(s))
}

/// Whether this normalised path is a shortcut file, which is never created,
/// changed, moved or deleted.
pub fn shortcut(path: &str) -> bool {
    let last = fold(path.rsplit('/').next().unwrap_or(path));
    SHORTCUT_NAMES.contains(&last.as_str()) || SHORTCUT_SUFFIXES.iter().any(|s| last.ends_with(s))
}

/// At most `limit` characters of `text`.
fn chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// At most `limit` characters of `text`, ending in … when it was cut.
fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        format!("{}…", chars(text, limit))
    } else {
        text.to_owned()
    }
}

/// A path as the model wrote it, normalised: relative to the top of the folder, with
/// / between names. `root_ok`: the top itself ("" or ".") is allowed. A path that
/// breaks a rule gives the sentence the model is told.
pub fn path(raw: &str, root_ok: bool) -> Result<String, String> {
    let raw = match raw.strip_suffix('/') {
        Some(stripped) if raw.len() > 1 => stripped,
        _ => raw,
    };
    if raw.is_empty() || raw == "." {
        return if root_ok {
            Ok(String::new())
        } else {
            Err("Name a file, such as chapters/ch2.tex.".into())
        };
    }
    if raw.chars().any(invisible) {
        return Err("Paths cannot hold control or invisible characters.".into());
    }
    if raw.contains(['\\', ':']) {
        return Err("Use / between folders; paths cannot hold \\ or :.".into());
    }
    if raw.starts_with('/') {
        return Err(
            "Paths are relative to the folder, such as chapters/ch2.tex, never starting with /."
                .into(),
        );
    }
    if raw.len() > PATH_MAX_BYTES {
        return Err("That path is too long.".into());
    }
    for part in raw.split('/') {
        if part.is_empty() {
            return Err("Paths cannot hold //.".into());
        }
        if part == "." || part == ".." {
            return Err("Paths cannot hold . or .. as a folder.".into());
        }
        if part.len() > NAME_MAX_BYTES {
            return Err("A name in that path is too long.".into());
        }
        if part.ends_with(' ') || part.ends_with('.') {
            return Err("Names cannot end with a space or a dot.".into());
        }
        if part
            .as_bytes()
            .windows(2)
            .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
        {
            return Err("Names cannot hold ~ followed by a digit.".into());
        }
        if never_read(part) {
            return Err(format!(
                "{} is never read or changed: .git, .env files and key files stay private.",
                chars(&shown(raw), 120)
            ));
        }
    }
    Ok(raw.to_owned())
}

/// A path argument: missing or null is "", anything but text is refused.
fn path_arg(args: &Value, key: &str, root_ok: bool) -> Result<String, String> {
    match &args[key] {
        Value::Null => path("", root_ok),
        Value::String(raw) => path(raw, root_ok),
        _ => Err("Paths are text, such as chapters/ch2.tex.".into()),
    }
}

/// An optional whole-number argument within `range`.
fn within(value: &Value, range: std::ops::RangeInclusive<i64>) -> bool {
    value.is_null() || value.as_i64().is_some_and(|n| range.contains(&n))
}

/// Whether a search glob stays within what the browser matches quickly: names with
/// *, ?, ** and one level of {a,b}.
fn glob_allowed(glob: &str) -> bool {
    if glob.len() > GLOB_MAX_BYTES
        || glob.chars().any(invisible)
        || glob.contains(['\\', ':'])
        || glob.starts_with('/')
        || glob.split('/').any(|part| part == "..")
        || glob.matches('*').count() > 16
    {
        return false;
    }
    let (mut open, mut alternatives) = (false, 0);
    for c in glob.chars() {
        match c {
            '{' if open => return false,
            '{' => {
                open = true;
                alternatives += 1;
            }
            ',' if open => alternatives += 1,
            '}' if open => open = false,
            _ => {}
        }
    }
    alternatives <= 32
}

/// Whether any text in the value, an argument's name included, holds U+0000, which
/// the database cannot store.
fn has_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(has_nul),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| key.contains('\0') || has_nul(item)),
        _ => false,
    }
}

/// Whether a tool changes the folder: everything but list, read and search.
pub(super) fn is_change(tool: &str) -> bool {
    !READ_TOOLS.contains(&tool)
}

/// Checks a call against the rules before it is filed or put to the person: the
/// paths, the sizes, and what is never changed. The error is the sentence the
/// model is told.
pub fn check(tool: &str, args: &Value) -> Result<(), String> {
    let text = |key: &str| args[key].as_str();
    let nul = || Err("Text cannot hold the NUL character.".to_owned());
    if ["old_text", "new_text", "content", "text", "glob"]
        .iter()
        .any(|key| has_nul(&args[*key]))
    {
        return nul();
    }
    let paths: Vec<String> = match tool {
        "list" => {
            path_arg(args, "path", true)?;
            if !within(&args["depth"], 1..=3) {
                return Err("depth is 1, 2 or 3.".into());
            }
            vec![]
        }
        "read" => {
            path_arg(args, "path", false)?;
            if !within(&args["offset"], 1..=i64::MAX) || !within(&args["limit"], 1..=2000) {
                return Err("offset starts at 1, and limit is 1 to 2000 lines.".into());
            }
            vec![]
        }
        "search" => {
            let given = |key: &str| match &args[key] {
                Value::Null => false,
                Value::String(s) => !s.is_empty(),
                _ => true,
            };
            if !given("text") && !given("glob") {
                return Err("Name text to find, a glob, or both.".into());
            }
            match &args["text"] {
                Value::Null => {}
                Value::String(t)
                    if t.chars().count() <= TEXT_MAX_CHARS
                        && !t.chars().any(|c| c != '\t' && invisible(c)) => {}
                _ => return Err("The text to find is too long, or holds a line break or an invisible character.".into()),
            }
            match &args["glob"] {
                Value::Null => {}
                Value::String(g) if glob_allowed(g) => {}
                _ => return Err("That glob is not allowed: use names with *, ?, ** and {a,b}, at most 16 stars.".into()),
            }
            path_arg(args, "path", true)?;
            vec![]
        }
        "edit" => {
            let p = path_arg(args, "path", false)?;
            let old = text("old_text")
                .filter(|t| !t.is_empty())
                .ok_or("old_text is empty: copy the text to replace from the file.")?;
            let new = match &args["new_text"] {
                Value::Null => Some(""),
                other => other.as_str(),
            };
            let new = new
                .filter(|t| old.len() <= EDIT_MAX_BYTES && t.len() <= EDIT_MAX_BYTES)
                .ok_or("old_text and new_text can be at most 64 KB each: make the change in smaller edits.")?;
            // What the card would show as no change is no change to ask about.
            let diff = line_diff(old, new);
            if diff["added"] == 0 && diff["removed"] == 0 {
                return Err("old_text and new_text are the same, so nothing would change.".into());
            }
            if new.contains(KEY_MARK) {
                return Err("new_text holds [a key was removed here]: leave keys as they are and edit around them.".into());
            }
            vec![p]
        }
        "write" => {
            let p = path_arg(args, "path", false)?;
            let content = text("content")
                .filter(|c| c.len() <= WRITE_MAX_BYTES)
                .ok_or("content can be at most 256 KB: write a smaller file, or several.")?;
            if content.contains(KEY_MARK) {
                return Err("content holds [a key was removed here]: leave keys as they are and edit around them.".into());
            }
            vec![p]
        }
        "move" => {
            let from = path_arg(args, "from", false)?;
            let to = path_arg(args, "to", false)?;
            if fold(&from) == fold(&to) {
                return Err("from and to are the same path.".into());
            }
            vec![from, to]
        }
        "delete" => vec![path_arg(args, "path", false)?],
        _ => return Err(format!("There is no folder tool named {}.", shown(tool))),
    };
    // A read takes arguments it does not name, and they are filed with the call.
    if has_nul(args) {
        return nul();
    }
    if let Some(found) = paths.iter().find(|p| shortcut(p)) {
        let name = found.rsplit('/').next().unwrap_or(found);
        return Err(format!(
            "Chat does not create, change, move or delete shortcut files such as {}.",
            shown(name)
        ));
    }
    if let [from, to] = paths.as_slice() {
        if protected(to) && !protected(from) {
            return Err(format!(
                "{} is a file that runs or configures programs, so a file is never moved there. Create it with write, so its text shows.",
                chars(&shown(to), 120)
            ));
        }
    }
    Ok(())
}

/// What the person is asked to allow: the change, its paths and its whole diff.
/// Each item names the arguments it shows in full (`covers`), which the card then
/// leaves out.
pub fn changes(tool: &str, args: &Value) -> Result<Vec<Value>, String> {
    check(tool, args)?;
    let text = |key: &str| args[key].as_str().unwrap_or("");
    let p = |key: &str| path_arg(args, key, false).unwrap_or_default();
    Ok(match tool {
        "edit" => vec![json!({"verb":"Edit","what":p("path"),"facts":[],
            "diff":line_diff(text("old_text"), text("new_text")),
            "covers":["path","old_text","new_text"]})],
        "write" => {
            let content = text("content");
            let (verb, facts) = if args["overwrite"] == true {
                ("Replace", json!([["Replaces", "the whole file"]]))
            } else {
                ("Create", json!([]))
            };
            vec![
                json!({"verb":verb,"what":p("path"),"facts":facts,"bytes":content.len(),
                "diff":line_diff("", content),"covers":["path","content","overwrite"]}),
            ]
        }
        "move" => vec![
            json!({"verb":"Move","what":p("from"),"facts":[["To",p("to")]],"covers":["from","to"]}),
        ],
        "delete" => vec![json!({"verb":"Delete","what":p("path"),
            "facts":[["Deleted","for good, not to the trash"]],"covers":["path"]})],
        _ => vec![],
    })
}

/// The lines of both texts as the diff compares them: split on \n with nothing
/// dropped, so a \r stays with its line. A text ending in \n has an empty last piece,
/// left out only where that hides nothing: when both texts end so, or the other one is
/// empty. Two texts that differ therefore always differ in a line.
fn lines<'a>(old: &'a str, new: &'a str) -> (Vec<&'a str>, Vec<&'a str>) {
    let pieces = |text: &'a str| -> Vec<&'a str> {
        if text.is_empty() {
            vec![]
        } else {
            text.split('\n').collect()
        }
    };
    let (mut a, mut b) = (pieces(old), pieces(new));
    let (old_ends, new_ends) = (old.ends_with('\n'), new.ends_with('\n'));
    if old_ends && (new_ends || new.is_empty()) {
        a.pop();
    }
    if new_ends && (old_ends || old.is_empty()) {
        b.pop();
    }
    (a, b)
}

/// Every line of both texts once: the lines they share at the start and the end,
/// and what differs between them as removed, then added.
pub fn line_diff(old: &str, new: &str) -> Value {
    let (old, new) = lines(old, new);
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut shown = vec![];
    shown.extend(old[..prefix].iter().map(|l| json!([" ", l])));
    shown.extend(
        old[prefix..old.len() - suffix]
            .iter()
            .map(|l| json!(["-", l])),
    );
    shown.extend(
        new[prefix..new.len() - suffix]
            .iter()
            .map(|l| json!(["+", l])),
    );
    shown.extend(old[old.len() - suffix..].iter().map(|l| json!([" ", l])));
    json!({"added": new.len() - suffix - prefix, "removed": old.len() - suffix - prefix, "lines": shown})
}

/// A path argument for the step line: normalised, or as written when it breaks a rule.
fn summary_path(args: &Value, key: &str, root_ok: bool) -> String {
    path_arg(args, key, root_ok)
        .unwrap_or_else(|_| chars(&shown(args[key].as_str().unwrap_or("")), 120))
}

/// The step line of a call, such as "thesis · read chapters/ch2.tex".
pub fn summary(connection: &str, tool: &str, args: &Value) -> String {
    let doing = match tool {
        "list" => match summary_path(args, "path", true) {
            p if p.is_empty() => "list".to_owned(),
            p => format!("list {p}/"),
        },
        "read" => format!("read {}", summary_path(args, "path", false)),
        "search" => {
            let short = |key: &str| {
                args[key]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .map(|t| cut(&shown(t), 60))
            };
            let p = summary_path(args, "path", true);
            let below = if p.is_empty() { p } else { format!("{p}/") };
            match (short("text"), short("glob")) {
                (Some(text), Some(glob)) => format!("search \"{text}\" in {below}{glob}"),
                (Some(text), None) if below.is_empty() => format!("search \"{text}\""),
                (Some(text), None) => format!("search \"{text}\" in {below}"),
                (None, Some(glob)) => format!("find {below}{glob}"),
                (None, None) => "search".to_owned(),
            }
        }
        "edit" => format!("edit {}", summary_path(args, "path", false)),
        "write" if args["overwrite"] == true => {
            format!("replace {}", summary_path(args, "path", false))
        }
        "write" => format!("create {}", summary_path(args, "path", false)),
        "move" => format!(
            "move {} to {}",
            summary_path(args, "from", false),
            summary_path(args, "to", false)
        ),
        "delete" => format!("delete {}", summary_path(args, "path", false)),
        other => shown(other),
    };
    format!("{connection} · {}", doing.trim_end())
}

/// The browser's note on a result, as the step line shows it: one line of visible
/// characters, at most NOTE_MAX_CHARS.
pub(super) fn clean_note(note: &str) -> String {
    let visible: String = note.chars().filter(|c| !invisible(*c)).collect();
    let words: Vec<&str> = visible.split_whitespace().collect();
    chars(&words.join(" "), NOTE_MAX_CHARS)
}

/// The step's final line: the summary, and the browser's note when the call worked.
pub fn finished(summary: &str, ok: bool, note: Option<&str>) -> String {
    match note.map(clean_note).filter(|n| ok && !n.is_empty()) {
        Some(note) => format!("{summary} ({note})"),
        None => summary.to_owned(),
    }
}

/// What the model is told of a change in a folder set to Read.
pub fn set_to_read(connection: &str) -> String {
    format!("{connection} is set to Read, so its files cannot be changed. The person can change that under {PAGE}.")
}

/// What the model is told when a change waited for the folder to be opened and the person
/// set the folder to ask before changes meanwhile.
pub fn asks_first(connection: &str) -> String {
    format!("The person set {connection} to ask before changes while this one waited, so it did not run. Make the same call again and they are asked.")
}

/// What the model is told when the browser session that sent the message is not there.
pub fn signed_out(connection: &str) -> String {
    format!("{connection} can be used only from the browser that sent this message, while it is signed in.")
}

/// What the model is told when no tab carried a call out in time.
pub fn unanswered(connection: &str) -> String {
    format!("{connection} was not open in a browser tab of the person's for 10 minutes, or lost its access there, so this did not run. The person can open it from the chat or under {PAGE}, then ask again.")
}

/// Whether the person has any folder, on or off: then the model is not offered to
/// ask for one. A read that fails counts as having one.
pub async fn owns_any(pool: &PgPool, owner: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM connections WHERE owner_id=$1 AND kind='folder')",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of rules or cases shared with the browser's code, read at test time.
    fn shared(name: &str) -> Value {
        let path = format!("{}/ui/lib/folders/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn tools_follow_the_mode() {
        let names = |mode| -> Vec<String> { tools(mode).into_iter().map(|t| t.name).collect() };
        assert_eq!(names(Mode::Read), ["list", "read", "search"]);
        assert_eq!(
            names(Mode::Change),
            ["list", "read", "search", "edit", "write", "move", "delete"]
        );
        assert!(tools(Mode::Read).iter().all(|t| t.read_only));
        let change = tools(Mode::Change);
        assert!(change[..3].iter().all(|t| t.read_only));
        assert!(change[3..].iter().all(|t| !t.read_only));
        let required: Vec<Value> = change
            .iter()
            .map(|t| t.input_schema["required"].clone())
            .collect();
        assert_eq!(
            required,
            [
                json!([]),
                json!(["path"]),
                json!([]),
                json!(["path", "old_text", "new_text"]),
                json!(["path", "content"]),
                json!(["from", "to"]),
                json!(["path"])
            ]
        );
        let titles: Vec<String> = change.into_iter().filter_map(|t| t.title).collect();
        assert_eq!(
            titles,
            [
                "List folder",
                "Read file",
                "Search files",
                "Edit file",
                "Write file",
                "Move file",
                "Delete file"
            ]
        );
        assert_eq!(mode(&json!({"mode":"change"})), Mode::Change);
        assert_eq!(mode(&json!({})), Mode::Read);
    }

    #[test]
    fn options_keep_the_mode_and_the_folder_name() {
        assert_eq!(
            clean_options(&json!({"folder":"thesis"}), None).unwrap(),
            json!({"mode":"read","folder":"thesis"})
        );
        assert_eq!(
            clean_options(&json!({"mode":"change","folder":"thesis","x":1}), None).unwrap(),
            json!({"mode":"change","folder":"thesis"})
        );
        assert!(clean_options(&json!({"mode":"write","folder":"thesis"}), None).is_err());
        assert!(clean_options(&json!({"mode":"read"}), None).is_err());
        assert!(clean_options(&json!({"folder":""}), None).is_err());
        assert!(clean_options(&json!({"folder":"a/b"}), None).is_err());
        assert!(clean_options(&json!({"folder":"a\\b"}), None).is_err());
        assert!(clean_options(&json!({"folder":"thesis\u{202E}fdp"}), None).is_err());
        assert!(clean_options(&json!({"folder":"x".repeat(256)}), None).is_err());
        assert!(clean_options(&json!({"folder":"x".repeat(255)}), None).is_ok());
        let stored = json!({"mode":"read","folder":"thesis"});
        assert_eq!(
            clean_options(&json!({"mode":"change","folder":"other"}), Some(&stored)).unwrap(),
            json!({"mode":"change","folder":"thesis"})
        );
        assert!(clean_options(&json!({"mode":"write"}), Some(&stored)).is_err());
    }

    #[test]
    fn paths_follow_the_shared_cases() {
        let cases = shared("path-cases.json");
        let cases = cases.as_array().unwrap();
        assert!(cases.len() > 20);
        for case in cases {
            let raw = case["raw"].as_str().unwrap();
            let root_ok = case["rootOk"].as_bool().unwrap();
            let got = path(raw, root_ok);
            match (case["ok"].as_str(), case["error"].as_str()) {
                (Some(ok), _) => assert_eq!(got, Ok(ok.to_owned()), "{raw:?}"),
                (None, Some(error)) => assert_eq!(got, Err(error.to_owned()), "{raw:?}"),
                _ => panic!("a case without ok or error: {case}"),
            }
        }
        // A path that is not text is refused in a call's arguments.
        assert_eq!(
            check("read", &json!({"path":3})),
            Err("Paths are text, such as chapters/ch2.tex.".into())
        );
    }

    #[test]
    fn names_follow_the_shared_cases() {
        let cases = shared("name-cases.json");
        for case in cases.as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            assert_eq!(
                name.split('/').any(never_read),
                case["neverRead"] == true,
                "never read: {name:?}"
            );
            assert_eq!(
                protected(name),
                case["protected"] == true,
                "protected: {name:?}"
            );
            assert_eq!(
                shortcut(name),
                case["shortcut"] == true,
                "shortcut: {name:?}"
            );
        }
        for name in [
            ".env",
            ".ENV",
            ".env.local",
            ".env-local",
            ".env_prod",
            "prod.env",
            ".envrc",
            ".env~",
            "#.env#",
            "..env.swp",
            "secrets.json.bak",
            "id_rsa.old",
            "ID_RSA",
            "terraform.tfvars",
            "x.keytab",
            ".s3cfg",
            ".ｅｎｖ",
            ".htpaßwd",
            "ıd_rsa",
        ] {
            assert!(never_read(name), "{name}");
        }
        for name in ["id_rsa.pub", "environment.tex", "tokens.md", "keynote.txt"] {
            assert!(!never_read(name), "{name}");
        }
        for path in [
            "Makefile",
            ".vscode/tasks.json",
            ".github/workflows/x.yml",
            "latexmkrc",
            "tools/build.mk",
        ] {
            assert!(protected(path), "{path}");
        }
        for path in ["chapters/ch2.tex", "scripts/plot.py", "scripts/run.py"] {
            assert!(!protected(path), "{path}");
        }
        assert!(shortcut("x.LNK"));
        assert!(shortcut("desktop.ini"));
    }

    #[test]
    fn the_server_rules_match_the_browser_rules() {
        let rules = shared("rules.json");
        let list = |key: &str| -> Vec<String> {
            rules[key]
                .as_array()
                .unwrap_or_else(|| panic!("rules.json has no {key}"))
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };
        for (key, ours) in [
            ("names", NAMES),
            ("prefixes", PREFIXES),
            ("suffixes", SUFFIXES),
            ("decorations", DECORATIONS),
            ("protectedNames", PROTECTED_NAMES),
            ("protectedSuffixes", PROTECTED_SUFFIXES),
            ("shortcutNames", SHORTCUT_NAMES),
            ("shortcutSuffixes", SHORTCUT_SUFFIXES),
        ] {
            assert_eq!(list(key), ours, "{key}");
        }
        assert_eq!(rules["pattern"], PATTERN);
        let ranges: Vec<(u32, u32)> = rules["invisible"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r[0].as_u64().unwrap() as u32, r[1].as_u64().unwrap() as u32))
            .collect();
        assert_eq!(ranges, INVISIBLE);
        assert!(INVISIBLE.windows(2).all(|w| w[0].1 < w[1].0), "sorted");
        // The pattern is matched by hand; it agrees with the expression on these.
        for (name, matches) in [
            ("id_rsa", true),
            ("id_foo2", true),
            ("id_", false),
            ("id_rsa.pub", false),
            ("xid_rsa", false),
            ("id_RSA", false),
        ] {
            assert_eq!(key_file(name), matches, "{name}");
        }
    }

    #[test]
    fn line_diffs_match_the_shared_cases() {
        let cases = shared("diff-cases.json");
        let cases = cases.as_array().unwrap();
        assert!(cases.len() >= 7);
        for case in cases {
            let old = case["old"].as_str().unwrap();
            let new = case["new"].as_str().unwrap();
            assert_eq!(
                line_diff(old, new),
                json!({"added":case["added"],"removed":case["removed"],"lines":case["lines"]}),
                "{old:?} -> {new:?}"
            );
        }
    }

    /// Texts that differ never give a card without a removed or an added line, and an
    /// edit whose card would show no change is refused.
    #[test]
    fn a_change_always_shows_as_a_changed_line() {
        let texts = [
            "", "\n", "\n\n", "a", "a\n", "a\n\n", "a\r", "a\r\n", "a\nb", "a\nb\n", "a\r\nb",
        ];
        for old in texts {
            for new in texts {
                let diff = line_diff(old, new);
                let shown = diff["added"] != 0 || diff["removed"] != 0;
                assert_eq!(shown, old != new, "{old:?} -> {new:?}: {diff}");
                if !old.is_empty() {
                    let args = json!({"path":"run.sh","old_text":old,"new_text":new});
                    assert_eq!(check("edit", &args).is_ok(), shown, "{old:?} -> {new:?}");
                }
            }
        }
        // A line break after a comment mark turns the rest of its line into a command.
        let card = changes(
            "edit",
            &json!({"path":"run.sh","old_text":"# ","new_text":"# \n"}),
        )
        .unwrap();
        assert_eq!(
            card[0]["diff"],
            json!({"added":1,"removed":0,"lines":[[" ","# "],["+",""]]})
        );
    }

    #[test]
    fn an_edit_without_new_text_removes_the_old() {
        for args in [
            json!({"path":"a.tex","old_text":"a\n"}),
            json!({"path":"a.tex","old_text":"a\n","new_text":null}),
        ] {
            assert_eq!(check("edit", &args), Ok(()), "{args}");
            assert_eq!(
                changes("edit", &args).unwrap()[0]["diff"],
                json!({"added":0,"removed":1,"lines":[["-","a"]]}),
                "{args}"
            );
        }
    }

    #[test]
    fn text_with_a_nul_is_refused() {
        for (tool, args) in [
            ("edit", json!({"path":"a","old_text":"a\0","new_text":"b"})),
            ("edit", json!({"path":"a","old_text":"a","new_text":"b\0"})),
            ("write", json!({"path":"a","content":"\0"})),
            ("search", json!({"text":"a\0b"})),
            ("search", json!({"glob":"*\0"})),
            // Nor in an argument a read does not take, which is filed as well.
            ("read", json!({"path":"a","extra":["\0"]})),
            ("list", json!({"extra\0":1})),
        ] {
            assert_eq!(
                check(tool, &args),
                Err("Text cannot hold the NUL character.".into()),
                "{tool} {args}"
            );
        }
        assert_eq!(
            check("read", &json!({"path":"a\0"})),
            Err("Paths cannot hold control or invisible characters.".into())
        );
    }

    #[test]
    fn an_edit_card_shows_every_line_and_covers_its_arguments() {
        let items = changes(
            "edit",
            &json!({"path":"chapters/ch2.tex/","old_text":"a\nb 4% gain\nc","new_text":"a\nb 4.2% gain\nc"}),
        )
        .unwrap();
        assert_eq!(
            items,
            [json!({"verb":"Edit","what":"chapters/ch2.tex","facts":[],
                "diff":{"added":1,"removed":1,"lines":[[" ","a"],["-","b 4% gain"],["+","b 4.2% gain"],[" ","c"]]},
                "covers":["path","old_text","new_text"]})]
        );
        // Reads are never put to the person.
        assert_eq!(
            changes("read", &json!({"path":"a.tex"})).unwrap(),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn a_write_card_names_create_or_replace_and_its_size() {
        let created = changes(
            "write",
            &json!({"path":"notes/summary.md","content":"é\nb\n"}),
        )
        .unwrap();
        assert_eq!(
            created,
            [
                json!({"verb":"Create","what":"notes/summary.md","facts":[],"bytes":5,
                "diff":{"added":2,"removed":0,"lines":[["+","é"],["+","b"]]},
                "covers":["path","content","overwrite"]})
            ]
        );
        let replaced = changes(
            "write",
            &json!({"path":"notes.md","content":"x","overwrite":true}),
        )
        .unwrap();
        assert_eq!(replaced[0]["verb"], "Replace");
        assert_eq!(
            replaced[0]["facts"],
            json!([["Replaces", "the whole file"]])
        );
        assert_eq!(replaced[0]["bytes"], 1);
        assert_eq!(
            changes(
                "write",
                &json!({"path":"a.md","content":"x","overwrite":false})
            )
            .unwrap()[0]["verb"],
            "Create"
        );
    }

    #[test]
    fn move_and_delete_cards() {
        assert_eq!(
            changes("move", &json!({"from":"a.tex","to":"old/a.tex"})).unwrap(),
            [
                json!({"verb":"Move","what":"a.tex","facts":[["To","old/a.tex"]],"covers":["from","to"]})
            ]
        );
        assert_eq!(
            changes("delete", &json!({"path":"draft.tex"})).unwrap(),
            [
                json!({"verb":"Delete","what":"draft.tex","facts":[["Deleted","for good, not to the trash"]],"covers":["path"]})
            ]
        );
        assert!(changes("delete", &json!({"path":""})).is_err());
        assert!(changes("move", &json!({"from":".env","to":"x"})).is_err());
    }

    #[test]
    fn oversized_or_empty_changes_are_refused() {
        let edit = |old: &str, new: &str| {
            check(
                "edit",
                &json!({"path":"a.tex","old_text":old,"new_text":new}),
            )
        };
        assert_eq!(
            edit("", "x"),
            Err("old_text is empty: copy the text to replace from the file.".into())
        );
        let big = "x".repeat(EDIT_MAX_BYTES + 1);
        let refused = Err(
            "old_text and new_text can be at most 64 KB each: make the change in smaller edits."
                .into(),
        );
        assert_eq!(edit(&big, "x"), refused);
        assert_eq!(edit("x", &big), refused);
        assert!(edit(&"x".repeat(EDIT_MAX_BYTES), "y").is_ok());
        assert_eq!(
            edit("same", "same"),
            Err("old_text and new_text are the same, so nothing would change.".into())
        );
        assert_eq!(
            edit("key", "key [a key was removed here]"),
            Err("new_text holds [a key was removed here]: leave keys as they are and edit around them.".into())
        );
        assert!(edit("remove me", "").is_ok());
        let write = |content: &str| check("write", &json!({"path":"a.md","content":content}));
        assert_eq!(
            write(&"x".repeat(WRITE_MAX_BYTES + 1)),
            Err("content can be at most 256 KB: write a smaller file, or several.".into())
        );
        assert!(write(&"x".repeat(WRITE_MAX_BYTES)).is_ok());
        assert!(write("token = [a key was removed here]").is_err());
        assert_eq!(
            check("move", &json!({"from":"Notes.md","to":"notes.MD"})),
            Err("from and to are the same path.".into())
        );
        assert_eq!(
            check("move", &json!({"from":"a.md","to":"a.md/"})),
            Err("from and to are the same path.".into())
        );
        assert_eq!(
            check("forget", &json!({})),
            Err("There is no folder tool named forget.".into())
        );
        // Reads are checked too: their arguments and the search's text and glob.
        assert_eq!(
            check("list", &json!({"depth":4})),
            Err("depth is 1, 2 or 3.".into())
        );
        assert!(check("list", &json!({"depth":3,"path":"chapters"})).is_ok());
        assert_eq!(
            check("read", &json!({"path":"a.tex","limit":2001})),
            Err("offset starts at 1, and limit is 1 to 2000 lines.".into())
        );
        assert!(check("read", &json!({"path":"a.tex","offset":0})).is_err());
        assert_eq!(
            check("search", &json!({"text":"","glob":""})),
            Err("Name text to find, a glob, or both.".into())
        );
        let text_refused = Err(
            "The text to find is too long, or holds a line break or an invisible character.".into(),
        );
        assert_eq!(check("search", &json!({"text":"a\nb"})), text_refused);
        assert_eq!(
            check("search", &json!({"text":"x".repeat(1001)})),
            text_refused
        );
        assert!(check("search", &json!({"text":"a\tb"})).is_ok());
        let glob_refused = Err(
            "That glob is not allowed: use names with *, ?, ** and {a,b}, at most 16 stars.".into(),
        );
        for glob in [
            "../*.tex",
            "/etc/*",
            "a\\b",
            "c:*",
            "{a,{b,c}}",
            "*".repeat(17).as_str(),
            format!("{{{}}}", ["a"; 33].join(",")).as_str(),
            "x\u{202E}",
        ] {
            assert_eq!(
                check("search", &json!({"glob":glob})),
                glob_refused,
                "{glob}"
            );
        }
        for glob in [
            "*.tex",
            "*.{tex,bib}",
            "chapters/**/*.md",
            "*".repeat(16).as_str(),
        ] {
            assert!(check("search", &json!({"glob":glob})).is_ok(), "{glob}");
        }
        assert!(check("search", &json!({"text":"gain","path":".git"})).is_err());
    }

    #[test]
    fn moving_onto_a_protected_name_is_refused() {
        assert_eq!(
            check("move", &json!({"from":"notes.txt","to":"Makefile"})),
            Err("Makefile is a file that runs or configures programs, so a file is never moved there. Create it with write, so its text shows.".into())
        );
        assert!(check(
            "move",
            &json!({"from":"notes.txt","to":".vscode/tasks.json"})
        )
        .is_err());
        // From one protected name to another, and away from one, are allowed.
        assert!(check("move", &json!({"from":"tools/a.mk","to":"tools/b.mk"})).is_ok());
        assert!(check("move", &json!({"from":"Makefile","to":"old/Makefile.txt"})).is_ok());
        assert!(check("move", &json!({"from":"plot.py","to":"scripts/plot.py"})).is_ok());
    }

    #[test]
    fn shortcuts_are_refused() {
        for (tool, args) in [
            ("write", json!({"path":"docs/Home.lnk","content":"x"})),
            (
                "edit",
                json!({"path":"desktop.ini","old_text":"a","new_text":"b"}),
            ),
            ("move", json!({"from":"a.txt","to":"b.URL"})),
            ("move", json!({"from":"b.url","to":"a.txt"})),
            ("delete", json!({"path":"x.library-ms"})),
        ] {
            let refused = check(tool, &args).unwrap_err();
            assert!(
                refused.starts_with(
                    "Chat does not create, change, move or delete shortcut files such as "
                ),
                "{tool} {args}: {refused}"
            );
        }
        assert_eq!(
            check("delete", &json!({"path":"docs/Home.lnk"})),
            Err(
                "Chat does not create, change, move or delete shortcut files such as Home.lnk."
                    .into()
            )
        );
        // Reading one is allowed: it is text like any other.
        assert!(check("read", &json!({"path":"docs/link.url"})).is_ok());
    }

    #[test]
    fn summaries_name_each_call() {
        let s = |tool: &str, args: Value| summary("thesis", tool, &args);
        assert_eq!(s("list", json!({})), "thesis · list");
        assert_eq!(
            s("list", json!({"path":"chapters/"})),
            "thesis · list chapters/"
        );
        assert_eq!(
            s("read", json!({"path":"chapters/ch2.tex"})),
            "thesis · read chapters/ch2.tex"
        );
        assert_eq!(
            s("search", json!({"text":"gain","glob":"*.tex"})),
            "thesis · search \"gain\" in *.tex"
        );
        assert_eq!(
            s(
                "search",
                json!({"text":"gain","glob":"*.tex","path":"chapters"})
            ),
            "thesis · search \"gain\" in chapters/*.tex"
        );
        assert_eq!(
            s("search", json!({"text":"gain"})),
            "thesis · search \"gain\""
        );
        assert_eq!(
            s("search", json!({"text":"gain","path":"chapters"})),
            "thesis · search \"gain\" in chapters/"
        );
        assert_eq!(s("search", json!({"glob":"*.tex"})), "thesis · find *.tex");
        assert_eq!(
            s("search", json!({"glob":"*.tex","path":"chapters"})),
            "thesis · find chapters/*.tex"
        );
        assert_eq!(
            s("edit", json!({"path":"chapters/ch2.tex"})),
            "thesis · edit chapters/ch2.tex"
        );
        assert_eq!(
            s("write", json!({"path":"notes/summary.md"})),
            "thesis · create notes/summary.md"
        );
        assert_eq!(
            s("write", json!({"path":"notes.md","overwrite":true})),
            "thesis · replace notes.md"
        );
        assert_eq!(
            s("move", json!({"from":"a.tex","to":"old/a.tex"})),
            "thesis · move a.tex to old/a.tex"
        );
        assert_eq!(
            s("delete", json!({"path":"draft.tex"})),
            "thesis · delete draft.tex"
        );
        // A path that breaks the rules is shown as written, with what does not show
        // written out; long search text is cut.
        assert_eq!(
            s("read", json!({"path":"x\u{202E}fdp.tex"})),
            "thesis · read x⟨U+202E⟩fdp.tex"
        );
        assert_eq!(s("read", json!({"path":"../x"})), "thesis · read ../x");
        assert_eq!(
            s("search", json!({"text":"x".repeat(70)})),
            format!("thesis · search \"{}…\"", "x".repeat(60))
        );
        assert_eq!(
            s("search", json!({"text":"a\u{2066}b"})),
            "thesis · search \"a⟨U+2066⟩b\""
        );
        assert_eq!(shown("\u{E0041}"), "⟨U+E0041⟩");
    }

    #[test]
    fn a_note_is_cleaned_and_added_only_when_ok() {
        let line = "thesis · read chapters/ch2.tex";
        assert_eq!(
            finished(line, true, Some("lines 100 to 130, 2.1 KB")),
            "thesis · read chapters/ch2.tex (lines 100 to 130, 2.1 KB)"
        );
        assert_eq!(finished(line, false, Some("lines 1 to 2")), line);
        assert_eq!(finished(line, true, None), line);
        assert_eq!(finished(line, true, Some(" \u{202E}\n ")), line);
        assert_eq!(
            finished(line, true, Some("  +1\u{200B} \u{2028}−1\t")),
            "thesis · read chapters/ch2.tex (+1 −1)"
        );
        assert_eq!(clean_note(&"x".repeat(100)), "x".repeat(NOTE_MAX_CHARS));
    }

    #[test]
    fn the_request_card_carries_the_reason_and_a_name() {
        let card = card_entry(
            "c1",
            r#"{"reason":"To read the chapters of your thesis.","name":"the\u202esis\u0007"}"#,
        );
        assert_eq!(card["kind"], "folder-request");
        assert_eq!(card["tool"], "request_folder");
        assert_eq!(card["status"], "asked");
        assert_eq!(card["summary"], "Asked for a folder");
        assert_eq!(card["reason"], "To read the chapters of your thesis.");
        assert_eq!(card["name"], "thesis");
        assert_eq!(card_entry("c2", "nonsense")["reason"], "");
        let definition = request_definition();
        assert_eq!(definition["function"]["name"], REQUEST);
        assert_eq!(
            definition["function"]["parameters"]["required"],
            json!(["reason"])
        );
    }

    #[test]
    fn about_says_what_the_model_may_do() {
        let read = json!({"mode":"read","folder":"thesis"});
        let change = json!({"mode":"change","folder":"thesis"});
        assert_eq!(
            about(&read, true),
            "a folder on the person's own computer, opened in their browser; you can list, read and search its text files, not change them; paths are relative to the top of the folder and use /, such as chapters/ch2.tex"
        );
        assert_eq!(
            about(&change, true),
            "a folder on the person's own computer, opened in their browser; you can list, read and search its text files, and edit, write, move and delete files there, each change after the person's Allow; paths are relative to the top of the folder and use /, such as chapters/ch2.tex"
        );
        assert_eq!(
            about(&change, false),
            "a folder on the person's own computer, opened in their browser; you can list, read and search its text files, and edit, write, move and delete files there; paths are relative to the top of the folder and use /, such as chapters/ch2.tex"
        );
    }

    #[test]
    fn unanswered_and_lapsed_sentences() {
        assert_eq!(
            unanswered("thesis"),
            "thesis was not open in a browser tab of the person's for 10 minutes, or lost its access there, so this did not run. The person can open it from the chat or under Compute › Folders, then ask again."
        );
        assert_eq!(
            set_to_read("thesis"),
            "thesis is set to Read, so its files cannot be changed. The person can change that under Compute › Folders."
        );
        assert!(LAPSED.starts_with("The browser tab carrying out this change stopped answering"));
        assert!(is_change("edit") && !is_change("search"));
    }
}
