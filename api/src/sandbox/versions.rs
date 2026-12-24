//! After the model writes a file that names a Node.js version or a GitHub Action
//! (a workflow, an action.yml, a Dockerfile, a compose file, .nvmrc), Chat compares
//! what it wrote with today's releases and tells it what is out of date. Models
//! write the versions they were trained on, such as actions/checkout@v4 or Node.js
//! 20, and GitHub flags those as soon as the project is pushed. The newest releases
//! are looked up from the workspace, so nothing here goes stale with time.
use super::{tools, Sandbox, Sandboxes};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a looked-up release is trusted before it is looked up again.
const FRESH: Duration = Duration::from_secs(6 * 3600);
/// How long a lookup that found nothing is not tried again, so a workspace that cannot
/// reach GitHub or nodejs.org does not wait for them at every write.
const MISSED: Duration = Duration::from_secs(30 * 60);
/// Names looked up for one file; the rest are left unchecked until the next write.
const LOOKUPS: usize = 20;
/// Files larger than this are not read for versions.
const READ_LIMIT: usize = 256 * 1024;

/// What each person's pod found: the newest major release per GitHub repository, and
/// the Node.js LTS line under [`NODE`]; `None` when it found nothing. Kept per pod,
/// since the lookup runs in the pod, where its owner decides what `git` and `node`
/// answer: what one person's pod says is never told to another.
type Found = HashMap<String, (Option<u64>, Instant)>;
static LATEST: LazyLock<Mutex<HashMap<Uuid, Found>>> = LazyLock::new(Mutex::default);

/// Whether a remembered lookup still stands.
fn stands((major, at): &(Option<u64>, Instant)) -> bool {
    at.elapsed() < if major.is_some() { FRESH } else { MISSED }
}
const NODE: &str = "node";

/// A version the file names, with how it appears there.
#[derive(Debug, PartialEq)]
enum Named {
    Action { repo: String, major: u64 },
    Node { major: u64, said: String },
}

/// For each argument, prints `node vX.Y.Z` for the newest Node.js LTS release, or a
/// repository's tags as `owner/repo <sha>\trefs/tags/<tag>`, all at once. Lookups
/// that fail print nothing.
const LOOKUP: &str = r#"export GIT_TERMINAL_PROMPT=0
for key in "$@"; do
  if [ "$key" = node ]; then
    node -e 'fetch("https://nodejs.org/dist/index.json",{signal:AbortSignal.timeout(8000)}).then(r=>r.json()).then(d=>{const v=d.find(x=>x.lts);if(v)console.log("node "+v.version)}).catch(()=>{})' &
  else
    timeout 8 git ls-remote --tags --refs "https://github.com/$key" 2>/dev/null | sed "s#^#$key #" &
  fi
done
wait"#;

/// What is out of date in the file at `path`, for the tool result and its detail line;
/// None when the file names nothing checked, everything is current, or the lookup
/// could not be made.
pub async fn check(sb: &Sandboxes, sandbox: &Sandbox, path: &str) -> Option<(String, String)> {
    if !checked(path) {
        return None;
    }
    let (text, _) = tools::read_text(sb, sandbox, path, READ_LIMIT).await.ok()?;
    let named = named(path, &text);
    if named.is_empty() {
        return None;
    }
    let latest = latest(sb, sandbox, &named).await;
    let stale = stale(&named, &latest);
    if stale.is_empty() {
        return None;
    }
    let count = stale.len();
    Some((
        format!(
            "Out of date in {path}: {}. GitHub warns about old Node.js versions and the actions that run on them when the project is pushed: use the newest releases before replying.",
            stale.join("; ")
        ),
        format!(" · {count} out of date"),
    ))
}

/// Files that can name a Node.js version or an action.
fn checked(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    workflow(path)
        || dockerfile(name)
        || compose(name)
        || matches!(name, ".nvmrc" | ".node-version")
}

fn workflow(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let yaml = name.ends_with(".yml") || name.ends_with(".yaml");
    yaml && (path.contains(".github/workflows/") || matches!(name, "action.yml" | "action.yaml"))
}

fn dockerfile(name: &str) -> bool {
    name.starts_with("Dockerfile")
        || name.starts_with("Containerfile")
        || name.ends_with(".dockerfile")
}

fn compose(name: &str) -> bool {
    matches!(
        name,
        "compose.yml" | "compose.yaml" | "docker-compose.yml" | "docker-compose.yaml"
    )
}

/// The versions a file names.
fn named(path: &str, text: &str) -> Vec<Named> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut found = Vec::new();
    if matches!(name, ".nvmrc" | ".node-version") {
        let line = text.lines().map(str::trim).find(|l| !l.is_empty());
        if let Some(major) = line.and_then(|l| major(l.trim_start_matches('v'))) {
            found.push(Named::Node {
                major,
                said: format!("{name} {}", line.unwrap_or_default()),
            });
        }
        return found;
    }
    let yaml = workflow(path) || compose(name);
    for line in text.lines() {
        let line = line.split(" #").next().unwrap_or(line).trim();
        if dockerfile(name) {
            if let Some(rest) = strip_word(line, "FROM") {
                let image = rest
                    .split_whitespace()
                    .find(|word| !word.starts_with("--"))
                    .unwrap_or_default();
                found.extend(node_image(image));
            }
            continue;
        }
        if !yaml {
            continue;
        }
        let line = line.trim_start_matches("- ").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        match key.trim() {
            "uses" => found.extend(action(value)),
            "image" | "container" => found.extend(node_image(value)),
            "using" => {
                if let Some(major) = value.strip_prefix("node").and_then(major) {
                    found.push(Named::Node {
                        major,
                        said: format!("using: {value}"),
                    });
                }
            }
            "node-version" | "node_version" | "node-versions" | "node" => {
                // `node:` is a matrix only when it lists versions.
                if key.trim() == "node" && !value.starts_with('[') {
                    continue;
                }
                if value.contains("${{") || value.contains("lts") {
                    continue;
                }
                for word in value.trim_matches(['[', ']']).split(',') {
                    let word = word.trim().trim_matches(['"', '\'']);
                    if let Some(major) = major(word) {
                        found.push(Named::Node {
                            major,
                            said: format!("{} {word}", key.trim()),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// `rest` after `word` and a space, ignoring case, as Dockerfile instructions are.
fn strip_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let head = line.get(..word.len())?;
    let rest = &line[word.len()..];
    (head.eq_ignore_ascii_case(word) && rest.starts_with([' ', '\t'])).then_some(rest)
}

/// The major version at the start of `text` ("20", "20.11.1", "20.x"), if any.
fn major(text: &str) -> Option<u64> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    let rest = &text[digits.len()..];
    let ends = rest.is_empty() || rest.starts_with(['.', '-']);
    (ends && !digits.is_empty())
        .then(|| digits.parse().ok())
        .flatten()
}

/// The official Node.js image with a numbered tag: node:20, node:20-alpine,
/// docker.io/library/node:20.11.
fn node_image(image: &str) -> Option<Named> {
    let (name, tag) = image.split_once(':')?;
    let tag = tag.split('@').next().unwrap_or(tag);
    let official = [
        "node",
        "library/node",
        "docker.io/library/node",
        "docker.io/node",
    ];
    if !official.contains(&name) {
        return None;
    }
    Some(Named::Node {
        major: major(tag)?,
        said: format!("image {image}"),
    })
}

/// A GitHub Action pinned to a version tag: actions/checkout@v4 or
/// owner/repo/path@v2.1. Local actions, Docker images, commit SHAs and branches are
/// left alone.
fn action(value: &str) -> Option<Named> {
    let (path, reference) = value.split_once('@')?;
    if path.starts_with('.') || path.contains("://") {
        return None;
    }
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    let name = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !name(owner) || !name(repo) {
        return None;
    }
    let major = major(reference.strip_prefix('v')?)?;
    Some(Named::Action {
        repo: format!("{owner}/{repo}"),
        major,
    })
}

/// The newest major release of each action named and of Node.js LTS, from the cache
/// or looked up from the workspace. What could not be looked up is missing.
async fn latest(sb: &Sandboxes, sandbox: &Sandbox, named: &[Named]) -> HashMap<String, u64> {
    let mut wanted: Vec<String> = named
        .iter()
        .map(|n| match n {
            Named::Action { repo, .. } => repo.clone(),
            Named::Node { .. } => NODE.into(),
        })
        .collect();
    wanted.sort();
    wanted.dedup();
    let mut known = HashMap::new();
    {
        let mut cache = LATEST.lock().unwrap();
        cache.retain(|_, found| {
            found.retain(|_, entry| stands(entry));
            !found.is_empty()
        });
        if let Some(found) = cache.get(&sandbox.pod_id) {
            wanted.retain(|key| match found.get(key) {
                Some((major, _)) => {
                    known.extend(major.map(|major| (key.clone(), major)));
                    false
                }
                None => true,
            });
        }
    }
    wanted.truncate(LOOKUPS);
    if wanted.is_empty() {
        return known;
    }
    let args: Vec<&str> = wanted.iter().map(String::as_str).collect();
    let looked_up = match tools::sh(sb, sandbox, LOOKUP, &args, None, Duration::from_secs(15)).await
    {
        Ok((out, _, _)) => parse_lookup(&out),
        Err(_) => HashMap::new(),
    };
    let now = Instant::now();
    let mut cache = LATEST.lock().unwrap();
    let found = cache.entry(sandbox.pod_id).or_default();
    // Only what was asked for: the output is the pod's word.
    for key in wanted {
        let major = looked_up.get(&key).copied();
        known.extend(major.map(|major| (key.clone(), major)));
        found.insert(key, (major, now));
    }
    known
}

/// Reads [`LOOKUP`]'s output: the Node.js LTS line and each repository's highest
/// release tag (v7, v7.0.1 or 7.0.1; pre-releases and other tags are not releases).
fn parse_lookup(out: &str) -> HashMap<String, u64> {
    let mut latest = HashMap::new();
    for line in out.lines() {
        let Some((key, rest)) = line.split_once(' ') else {
            continue;
        };
        let version = if key == NODE {
            rest.trim().trim_start_matches('v')
        } else {
            let Some((_, tag)) = rest.split_once("refs/tags/") else {
                continue;
            };
            let tag = tag.trim().trim_start_matches('v');
            if !tag.chars().all(|c| c.is_ascii_digit() || c == '.') {
                continue;
            }
            tag
        };
        if let Some(major) = major(version) {
            let entry = latest.entry(key.to_owned()).or_insert(major);
            *entry = (*entry).max(major);
        }
    }
    latest
}

/// Each version older than the newest release, said the way the file says it.
fn stale(named: &[Named], latest: &HashMap<String, u64>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in named {
        let line = match n {
            Named::Action { repo, major } => latest
                .get(repo)
                .filter(|newest| major < newest)
                .map(|newest| format!("{repo}@v{major} (the newest is v{newest})")),
            Named::Node { major, said } => latest
                .get(NODE)
                .filter(|lts| major < lts)
                .map(|lts| format!("{said} (the current Node.js LTS is {lts})")),
        };
        if let Some(line) = line.filter(|line| !out.contains(line)) {
            out.push(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_that_found_nothing_is_tried_again_sooner() {
        let ago = |minutes: u64| Instant::now().checked_sub(Duration::from_secs(minutes * 60));
        // A machine up for less than this has no such instant; nothing to check then.
        if let (Some(recent), Some(older)) = (ago(29), ago(31)) {
            assert!(stands(&(None, recent)) && !stands(&(None, older)));
            assert!(stands(&(Some(7), older)));
        }
    }

    const WORKFLOW: &str = r#"name: Deploy
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    container: node:20-bookworm
    strategy:
      matrix:
        node: [18, "20", 26]
    steps:
      - uses: actions/checkout@v4 # pinned
      - uses: actions/setup-node@v7
        with:
          node-version: '20.x'
      - uses: actions/setup-node@0a44ba7841725637a19e28fa30b79a866c81b0a6
      - uses: ./.github/actions/local
      - uses: docker://alpine:3
      - uses: some one/x@v1
      - uses: github/codeql-action/init@v3.28.0
      - uses: actions/setup-node@v4
        with:
          node-version: ${{ matrix.node }}
      - uses: actions/setup-node@v4
        with:
          node-version: lts/*
"#;

    fn action(repo: &str, major: u64) -> Named {
        Named::Action {
            repo: repo.into(),
            major,
        }
    }

    fn node(major: u64, said: &str) -> Named {
        Named::Node {
            major,
            said: said.into(),
        }
    }

    #[test]
    fn a_workflow_names_its_actions_and_node_versions() {
        assert_eq!(
            named(".github/workflows/deploy.yml", WORKFLOW),
            [
                node(20, "image node:20-bookworm"),
                node(18, "node 18"),
                node(20, "node 20"),
                node(26, "node 26"),
                action("actions/checkout", 4),
                action("actions/setup-node", 7),
                node(20, "node-version 20.x"),
                action("github/codeql-action", 3),
                action("actions/setup-node", 4),
                action("actions/setup-node", 4),
            ]
        );
    }

    #[test]
    fn other_files_name_node_where_they_do() {
        assert_eq!(
            named("app/Dockerfile", "FROM --platform=$BUILDPLATFORM node:20-alpine AS build\nfrom docker.io/library/node:22.11.0\nFROM nginx:1.27\nFROM mynode:3\nFROM node:lts-slim\n"),
            [node(20, "image node:20-alpine"), node(22, "image docker.io/library/node:22.11.0")]
        );
        assert_eq!(
            named(".nvmrc", "\nv20.11.1\n"),
            [node(20, ".nvmrc v20.11.1")]
        );
        assert_eq!(named(".nvmrc", "lts/*\n"), []);
        assert_eq!(
            named(
                "action.yml",
                "runs:\n  using: 'node20'\n  main: dist/index.js\n"
            ),
            [node(20, "using: node20")]
        );
        assert_eq!(
            named("compose.yaml", "services:\n  web:\n    image: node:18\n"),
            [node(18, "image node:18")]
        );
        // A YAML file that is not a workflow names nothing.
        assert!(!checked("config/settings.yml"));
        assert!(checked(".github/workflows/ci.yaml") && checked("Dockerfile.dev"));
        assert!(!checked("src/App.tsx"));
    }

    #[test]
    fn lookups_read_the_newest_release_tag() {
        let out = "node v26.15.1\n\
            actions/checkout 11bd\trefs/tags/v4.2.2\n\
            actions/checkout 22ce\trefs/tags/v7.0.1\n\
            actions/checkout 33df\trefs/tags/v7\n\
            actions/checkout 44e0\trefs/tags/v8.0.0-beta.1\n\
            actions/checkout 55f1\trefs/tags/releases/v9\n\
            github/codeql-action 66a2\trefs/tags/codeql-bundle-v2.20.0\n\
            github/codeql-action 77b3\trefs/tags/v4.31.2\n";
        let latest = parse_lookup(out);
        assert_eq!(latest[NODE], 26);
        assert_eq!(latest["actions/checkout"], 7);
        assert_eq!(latest["github/codeql-action"], 4);
        assert_eq!(latest.len(), 3);
    }

    #[test]
    fn only_versions_older_than_the_newest_are_reported() {
        let latest = parse_lookup(
            "node v26.15.1\nactions/checkout a\trefs/tags/v7.0.1\nactions/setup-node b\trefs/tags/v7.2.0\n",
        );
        let named = named(".github/workflows/deploy.yml", WORKFLOW);
        assert_eq!(
            stale(&named, &latest),
            [
                "image node:20-bookworm (the current Node.js LTS is 26)",
                "node 18 (the current Node.js LTS is 26)",
                "node 20 (the current Node.js LTS is 26)",
                "actions/checkout@v4 (the newest is v7)",
                "node-version 20.x (the current Node.js LTS is 26)",
                "actions/setup-node@v4 (the newest is v7)",
            ]
        );
        // What could not be looked up is not reported.
        assert!(stale(&[action("github/codeql-action", 3)], &latest).is_empty());
        // A newer line than the LTS, such as a Current release, is fine.
        assert!(stale(&[node(27, "node 27")], &latest).is_empty());
    }
}
