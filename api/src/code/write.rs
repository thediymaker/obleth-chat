//! Changes to a project's code made on the server, without a workspace: files written
//! or removed in one commit on main, by a person, on top of the main they read. The
//! commit is built in a loaded repository with a temporary index and goes in through
//! `repo::advance`, so main still only moves forward and the project's size cap holds.
//! Callers keep the paths to a folder of their own; papers use it today.

use super::repo::{self, failed, Repo};
use super::workspace::Author;
use crate::error::ApiError;
use sqlx::PgPool;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The most a text file written on the server may hold.
pub const MAX_TEXT: usize = 500_000;
/// The most a figure may hold.
pub const MAX_FIGURE: usize = 10 * 1024 * 1024;
/// The kinds of file a paper's figures may be: PNG, JPEG and PDF for LaTeX, PNG, JPEG,
/// GIF, WebP and SVG for a Marp deck (the paper decides which; see `paper::add_figure`).
pub const FIGURE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "pdf", "svg", "gif", "webp"];
/// The longest path written.
const MAX_PATH: usize = 1000;

/// One file to write (`content`) or remove (None).
#[derive(Clone, Debug)]
pub struct Edit {
    pub path: String,
    pub content: Option<Vec<u8>>,
}

fn bad_path() -> ApiError {
    ApiError::bad("Choose a file name inside the paper's folder")
}

/// A path in the project made plain: parts joined by single slashes, `.` parts
/// dropped. Absolute paths, `..`, `.git` (in any case), backslashes and control
/// characters are refused rather than cleaned.
pub fn normalize(path: &str) -> Result<String, ApiError> {
    if path.len() > MAX_PATH
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(bad_path());
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err(bad_path()),
            p if p.eq_ignore_ascii_case(".git") => return Err(bad_path()),
            p if p.starts_with('-') => return Err(bad_path()),
            p if p.trim() != p => return Err(bad_path()),
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err(bad_path());
    }
    Ok(parts.join("/"))
}

/// `folder` made plain; '' is the top of the project.
pub fn normalize_folder(folder: &str) -> Result<String, ApiError> {
    if folder.trim_matches('/').is_empty() {
        return Ok(String::new());
    }
    normalize(folder)
}

/// `path` made plain, when it is inside `folder` ('' takes the whole project).
pub fn within(folder: &str, path: &str) -> Result<String, ApiError> {
    let path = normalize(path)?;
    if folder.is_empty() || path.starts_with(&format!("{folder}/")) {
        Ok(path)
    } else {
        Err(bad_path())
    }
}

/// The lower-case extension of a file name.
pub fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_figure(path: &str) -> bool {
    FIGURE_EXTENSIONS.contains(&extension(path).as_str())
}

/// Whether `bytes` bytes may be written at `path`: a figure up to 10 MB, anything
/// else up to 500,000 bytes.
pub fn check_size(path: &str, bytes: usize) -> Result<(), ApiError> {
    if is_figure(path) {
        if bytes > MAX_FIGURE {
            return Err(ApiError::bad("A figure may be up to 10 MB"));
        }
    } else if bytes > MAX_TEXT {
        return Err(ApiError::bad("A text file may be up to 500,000 bytes"));
    }
    Ok(())
}

/// One entry of a tree: its mode, kind (blob, tree or commit), id and size.
#[derive(Debug, Clone)]
pub struct Entry {
    pub mode: String,
    pub kind: String,
    pub sha: String,
    pub size: Option<i64>,
    pub path: String,
}

impl Entry {
    pub fn is_link(&self) -> bool {
        self.mode == "120000"
    }
    pub fn is_file(&self) -> bool {
        self.kind == "blob" && !self.is_link()
    }
}

/// `git ls-tree -l -z` output.
pub fn parse_tree(out: &[u8]) -> Vec<Entry> {
    String::from_utf8_lossy(out)
        .split('\0')
        .filter_map(|record| {
            let (meta, path) = record.split_once('\t')?;
            let mut m = meta.split_whitespace();
            Some(Entry {
                mode: m.next()?.to_owned(),
                kind: m.next()?.to_owned(),
                sha: m.next()?.to_owned(),
                size: m.next().and_then(|s| s.parse().ok()),
                path: path.to_owned(),
            })
        })
        .collect()
}

/// Paths are names, never patterns.
const LITERAL: (&str, &str) = ("GIT_LITERAL_PATHSPECS", "1");

impl Repo {
    /// The entries at exactly these paths in `rev`.
    pub async fn entries(&self, rev: &str, paths: &[&str]) -> Result<Vec<Entry>, ApiError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["ls-tree", "-l", "-z", rev, "--"];
        args.extend_from_slice(paths);
        let out = self.git_env(&args, &[LITERAL]).await?.check("read")?;
        Ok(parse_tree(&out.stdout))
    }

    /// Every file under `folder` ('' for all) in `rev`, links and folders' entries
    /// left out of nothing: callers see links and decide.
    pub async fn files_under(&self, rev: &str, folder: &str) -> Result<Vec<Entry>, ApiError> {
        let mut args = vec!["ls-tree", "-r", "-l", "-z", rev];
        if !folder.is_empty() {
            args.extend(["--", folder]);
        }
        let out = self.git_env(&args, &[LITERAL]).await?.check("read")?;
        Ok(parse_tree(&out.stdout))
    }

    /// A file's bytes in `rev`, or None when there is no file there. A link is not
    /// read through.
    pub async fn read_file(&self, rev: &str, path: &str) -> Result<Option<Vec<u8>>, ApiError> {
        let found = self.entries(rev, &[path]).await?;
        let Some(entry) = found.into_iter().find(|e| e.path == path && e.is_file()) else {
            return Ok(None);
        };
        let out = self
            .git(&["cat-file", "blob", &entry.sha])
            .await?
            .check("read")?;
        Ok(Some(out.stdout))
    }

    /// The tree of `base` (or of nothing) with `edits` made. Refuses to write over or
    /// through a link or a submodule, to write a file where a folder is, or under a
    /// file.
    pub async fn tree_with(&self, base: Option<&str>, edits: &[Edit]) -> Result<String, ApiError> {
        let index = self.path().join(format!("index-{}", Uuid::new_v4()));
        let index_path = index.to_string_lossy().into_owned();
        let env = [("GIT_INDEX_FILE", index_path.as_str()), LITERAL];
        let result = async {
            match base {
                Some(base) => self.git_env(&["read-tree", base], &env).await?,
                None => self.git_env(&["read-tree", "--empty"], &env).await?,
            }
            .check("prepare")?;
            if let Some(base) = base {
                self.check_targets(base, edits).await?;
            }
            for edit in edits {
                match &edit.content {
                    Some(bytes) => {
                        let sha = self.store_blob(bytes).await?;
                        let info = format!("100644,{sha},{}", edit.path);
                        let out = self
                            .git_env(&["update-index", "--add", "--cacheinfo", &info], &env)
                            .await?;
                        if !out.ok {
                            return Err(ApiError::conflict(format!(
                                "{} cannot be written: a file or folder of that name is in the way",
                                edit.path
                            )));
                        }
                    }
                    None => {
                        // Removing from an index wants a work tree; an empty one does.
                        let empty = self.path().join(format!("empty-{}", Uuid::new_v4()));
                        tokio::fs::create_dir_all(&empty)
                            .await
                            .map_err(|e| failed("save", &e.to_string()))?;
                        let tree = empty.to_string_lossy().into_owned();
                        let mut with_tree = env.to_vec();
                        with_tree.push(("GIT_WORK_TREE", tree.as_str()));
                        let out = self
                            .git_env(
                                &["update-index", "--force-remove", "--", &edit.path],
                                &with_tree,
                            )
                            .await;
                        let _ = tokio::fs::remove_dir(&empty).await;
                        out?.check("save")?;
                    }
                }
            }
            let tree = self
                .git_env(&["write-tree"], &env)
                .await?
                .check("save")?
                .text();
            Ok(tree.trim().to_owned())
        }
        .await;
        let _ = tokio::fs::remove_file(&index).await;
        result
    }

    /// Refuses edits that would go over or through a link or a submodule, put a file
    /// where a folder is, or put one under a file.
    async fn check_targets(&self, base: &str, edits: &[Edit]) -> Result<(), ApiError> {
        let mut wanted = BTreeSet::new();
        for edit in edits {
            let parts: Vec<&str> = edit.path.split('/').collect();
            for n in 1..=parts.len() {
                wanted.insert(parts[..n].join("/"));
            }
        }
        let paths: Vec<&str> = wanted.iter().map(String::as_str).collect();
        let found = self.entries(base, &paths).await?;
        for edit in edits {
            for entry in &found {
                let exact = entry.path == edit.path;
                let above = edit.path.starts_with(&format!("{}/", entry.path));
                if !(exact || above) {
                    continue;
                }
                // A link or submodule itself may be removed, never written or gone through.
                let removing = exact && edit.content.is_none();
                if (entry.is_link() || entry.kind == "commit") && !removing {
                    return Err(ApiError::bad(format!(
                        "{} goes through a link, which the paper's files may not",
                        edit.path
                    )));
                }
                if exact && entry.kind == "tree" {
                    return Err(ApiError::conflict(format!("{} is a folder", edit.path)));
                }
                if above && entry.kind == "blob" {
                    return Err(ApiError::conflict(format!(
                        "{} is a file, so nothing can go inside it",
                        entry.path
                    )));
                }
            }
        }
        Ok(())
    }

    async fn store_blob(&self, bytes: &[u8]) -> Result<String, ApiError> {
        let file = self.path().join(format!("blob-{}", Uuid::new_v4()));
        tokio::fs::write(&file, bytes)
            .await
            .map_err(|e| failed("save", &e.to_string()))?;
        let path = file.to_string_lossy().into_owned();
        let out = self
            .git(&["hash-object", "-w", "--no-filters", "--", &path])
            .await;
        let _ = tokio::fs::remove_file(&file).await;
        Ok(out?.check("save")?.text().trim().to_owned())
    }

    /// A commit of `edits` on top of main as `who`, as a bundle for `advance` (this
    /// copy's main moves to it). None when the edits change nothing.
    pub async fn commit_edits(
        &mut self,
        edits: &[Edit],
        who: &Author,
        message: &str,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        let old = self.main.clone();
        let tree = self.tree_with(old.as_deref(), edits).await?;
        if let Some(old) = &old {
            let current = self
                .git(&["rev-parse", &format!("{old}^{{tree}}")])
                .await?
                .check("read")?
                .text();
            if current.trim() == tree {
                return Ok(None);
            }
        }
        let env = [
            ("GIT_AUTHOR_NAME", who.name.as_str()),
            ("GIT_AUTHOR_EMAIL", who.email.as_str()),
            ("GIT_COMMITTER_NAME", who.name.as_str()),
            ("GIT_COMMITTER_EMAIL", who.email.as_str()),
        ];
        let mut args = vec!["commit-tree", tree.as_str()];
        if let Some(old) = &old {
            args.extend(["-p", old.as_str()]);
        }
        args.extend(["-m", message]);
        let commit = self
            .git_env(&args, &env)
            .await?
            .check("save")?
            .text()
            .trim()
            .to_owned();
        let mut update = vec!["update-ref", "refs/heads/main", commit.as_str()];
        if let Some(old) = &old {
            update.push(old);
        }
        self.git(&update).await?.check("save")?;
        self.main = Some(commit);
        // `advance` takes the bundle's HEAD, which in this bare repository is main.
        let exclude = old.as_ref().map(|old| format!("^{old}"));
        let mut revs = vec!["HEAD"];
        if let Some(exclude) = &exclude {
            revs.push(exclude);
        }
        Ok(Some(self.bundle(&revs).await?))
    }

    /// A three-way merge of one text: `mine` and `theirs` both changed `base`. The
    /// merged text, and whether parts of it clash (marked with <<<<<<<, ======= and
    /// >>>>>>> lines, labelled with `labels` for mine and theirs).
    pub async fn merge_text(
        &self,
        mine: &str,
        base: &str,
        theirs: &str,
        labels: (&str, &str),
    ) -> Result<(String, bool), ApiError> {
        let id = Uuid::new_v4();
        let names = ["mine", "base", "theirs"].map(|n| self.path().join(format!("merge-{id}-{n}")));
        for (name, text) in names.iter().zip([mine, base, theirs]) {
            tokio::fs::write(name, text)
                .await
                .map_err(|e| failed("combine", &e.to_string()))?;
        }
        let paths = names.clone().map(|n| n.to_string_lossy().into_owned());
        let out = self
            .git(&[
                "merge-file",
                "-p",
                "-L",
                labels.0,
                "-L",
                "base",
                "-L",
                labels.1,
                &paths[0],
                &paths[1],
                &paths[2],
            ])
            .await;
        for name in &names {
            let _ = tokio::fs::remove_file(name).await;
        }
        let out = out?;
        match out.code {
            Some(0) => Ok((out.text(), false)),
            Some(1..=127) => Ok((out.text(), true)),
            _ => Err(failed("combine", &out.stderr)),
        }
    }
}

/// What a commit on the server did.
#[derive(Debug)]
pub enum Written {
    /// Main is now `main`.
    Moved { main: String, commits: i64 },
    /// The edits changed nothing; main stays `main`.
    Unchanged { main: Option<String> },
    /// Main is no longer the one expected; nothing was written.
    Stale,
}

/// Commits `edits` on main as `who` (user `user`), when main is still `expected`.
/// Paths must already be checked by the caller with `within`; sizes are checked here.
pub async fn commit(
    pool: &PgPool,
    project: Uuid,
    user: Uuid,
    expected: Option<&str>,
    edits: &[Edit],
    who: &Author,
    message: &str,
) -> Result<Written, ApiError> {
    for edit in edits {
        normalize(&edit.path)?;
        if let Some(content) = &edit.content {
            check_size(&edit.path, content.len())?;
        }
    }
    let mut db = pool.acquire().await?;
    let mut server = Repo::load(&mut db, project).await?;
    drop(db);
    if server.main.as_deref() != expected {
        return Ok(Written::Stale);
    }
    let Some(bundle) = server.commit_edits(edits, who, message).await? else {
        return Ok(Written::Unchanged {
            main: server.main.clone(),
        });
    };
    match repo::advance(pool, project, user, expected, &bundle).await? {
        repo::Advance::Moved { main, commits } => Ok(Written::Moved { main, commits }),
        repo::Advance::Stale { .. } => Ok(Written::Stale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_made_plain_and_kept_inside_the_folder() {
        assert_eq!(normalize("paper//./main.tex").unwrap(), "paper/main.tex");
        assert_eq!(normalize("./paper/figs/").unwrap(), "paper/figs");
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "paper/../../x",
            "paper/../main.tex",
            ".git/config",
            "paper/.GIT/hooks/x",
            "paper\\main.tex",
            "paper/ma\nin.tex",
            "paper/-rf",
            "paper/..",
            "./.",
        ] {
            assert!(normalize(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            within("paper", "paper/sections/intro.tex").unwrap(),
            "paper/sections/intro.tex"
        );
        assert!(within("paper", "paperwork/x.tex").is_err());
        assert!(within("paper", "notes.tex").is_err());
        assert!(within("paper", "paper").is_err());
        assert_eq!(within("", "main.tex").unwrap(), "main.tex");
        assert_eq!(normalize_folder("/").unwrap(), "");
        assert_eq!(normalize_folder("paper/").unwrap(), "paper");
    }

    #[test]
    fn text_and_figures_have_their_own_size_caps() {
        assert!(check_size("paper/main.tex", MAX_TEXT).is_ok());
        assert!(check_size("paper/main.tex", MAX_TEXT + 1).is_err());
        assert!(check_size("paper/fig.PNG", MAX_TEXT + 1).is_ok());
        assert!(check_size("paper/fig.pdf", MAX_FIGURE).is_ok());
        assert!(check_size("paper/fig.svg", MAX_FIGURE + 1).is_err());
        assert!(is_figure("a/b.JPEG") && !is_figure("a/b.tex"));
    }
}
