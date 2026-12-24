//! A project's code on the server. Postgres keeps it as a chain of git bundles, each
//! adding the commits since the one before; any replica rebuilds a bare repository in a
//! temporary folder when it needs one. Writes hold the project's row lock, so main only
//! ever moves forward from the value a workspace merged with.

use super::workspace::Author;
use crate::error::ApiError;
use axum::http::StatusCode;
use sqlx::{PgConnection, PgPool};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use uuid::Uuid;

/// The most a single sync may add, and the most a project may hold.
pub const MAX_TRANSFER: usize = 64 * 1024 * 1024;
pub const MAX_PROJECT_BYTES: i64 = 256 * 1024 * 1024;
/// After this many bundles the chain is folded into one.
const COMPACT_AFTER: i64 = 30;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// The signal a process gets for writing a file past its size limit.
const SIGXFSZ: i32 = 25;

pub(crate) fn failed(what: &str, detail: &str) -> ApiError {
    tracing::warn!(what, detail, "git failed");
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Could not {what} the project's code"),
    )
}

pub struct Output {
    pub ok: bool,
    /// The exit code, when git exited rather than being stopped.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// It stopped because a file it was writing passed the limit it ran under.
    pub too_big: bool,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub(crate) fn check(self, what: &str) -> Result<Self, ApiError> {
        if self.ok {
            Ok(self)
        } else {
            Err(failed(what, &self.stderr))
        }
    }
}

/// Where a project's bundles are read from.
enum Source<'a> {
    Held(&'a mut PgConnection),
    Pool(&'a PgPool),
}

impl Source<'_> {
    async fn chain(&mut self, project: Uuid) -> Result<Vec<(i32, String)>, ApiError> {
        let query = sqlx::query_as(
            "SELECT seq, tip FROM project_code_bundles WHERE project_id = $1 ORDER BY seq",
        )
        .bind(project);
        Ok(match self {
            Self::Held(db) => query.fetch_all(&mut **db).await?,
            Self::Pool(pool) => query.fetch_all(*pool).await?,
        })
    }

    async fn bundle(
        &mut self,
        project: Uuid,
        seq: i32,
        tip: &str,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        let query = sqlx::query_scalar(
            "SELECT data FROM project_code_bundles WHERE project_id = $1 AND seq = $2 AND tip = $3",
        )
        .bind(project)
        .bind(seq)
        .bind(tip);
        Ok(match self {
            Self::Held(db) => query.fetch_optional(&mut **db).await?,
            Self::Pool(pool) => query.fetch_optional(*pool).await?,
        })
    }
}

/// A bare repository in a temporary folder, removed when dropped.
pub struct Repo {
    dir: PathBuf,
    pub main: Option<String>,
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Repo {
    pub(crate) async fn empty() -> Result<Self, ApiError> {
        let dir = std::env::temp_dir().join(format!("obleth-code-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| failed("prepare", &e.to_string()))?;
        let repo = Self { dir, main: None };
        repo.git(&["init", "-q", "--bare", "-b", "main", "."])
            .await?
            .check("prepare")?;
        Ok(repo)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Runs git in the repository with no user or system configuration, no hooks and
    /// no network, only local files (bundles).
    pub async fn git(&self, args: &[&str]) -> Result<Output, ApiError> {
        self.git_env(args, &[]).await
    }

    pub async fn git_env(&self, args: &[&str], env: &[(&str, &str)]) -> Result<Output, ApiError> {
        self.git_within(args, env, None).await
    }

    /// As `git_env`. With `file_bytes`, git and what it starts are stopped when a file
    /// they write grows past it, which is what bounds a fetch from somewhere else.
    pub async fn git_within(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        file_bytes: Option<usize>,
    ) -> Result<Output, ApiError> {
        let mut command = match file_bytes {
            None => Command::new("git"),
            Some(bytes) => {
                // The shell counts in 512-byte blocks.
                let mut shell = Command::new("sh");
                shell.args([
                    "-c",
                    "ulimit -f \"$0\" && exec git \"$@\"",
                    &(bytes.div_ceil(512) + 1).to_string(),
                ]);
                shell
            }
        };
        command
            .current_dir(&self.dir)
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
            )
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.file.allow=always",
                "-c",
                "core.quotepath=off",
            ])
            .args(args)
            .kill_on_drop(true);
        for (key, value) in env {
            command.env(key, value);
        }
        let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
            .await
            .map_err(|_| failed("read", "git timed out"))?
            .map_err(|e| {
                ApiError::unavailable(if e.kind() == std::io::ErrorKind::NotFound {
                    "Git is not installed on this server".into()
                } else {
                    format!("Could not run git: {e}")
                })
            })?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Ok(Output {
            ok: output.status.success(),
            code: output.status.code(),
            too_big: file_bytes.is_some()
                && !output.status.success()
                && (output.status.signal() == Some(SIGXFSZ)
                    || stderr.contains(&format!("died of signal {SIGXFSZ}"))
                    || stderr.contains("File too large")
                    || stderr.contains("File size limit exceeded")),
            stdout: output.stdout,
            stderr,
        })
    }

    /// Adds a bundle's commits; `refspec` names where its tip goes.
    async fn fetch(&self, data: &[u8], refspec: &str) -> Result<(), ApiError> {
        let file = self.dir.join(format!("in-{}.bundle", Uuid::new_v4()));
        tokio::fs::write(&file, data)
            .await
            .map_err(|e| failed("read", &e.to_string()))?;
        let path = file.to_string_lossy().into_owned();
        let result = self
            .git(&[
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                &path,
                refspec,
            ])
            .await;
        let _ = tokio::fs::remove_file(&file).await;
        result?.check("read")?;
        Ok(())
    }

    /// A bundle of `revs` (ref names and exclusions, as for git bundle create).
    pub async fn bundle(&self, revs: &[&str]) -> Result<Vec<u8>, ApiError> {
        let file = self.dir.join(format!("out-{}.bundle", Uuid::new_v4()));
        let path = file.to_string_lossy().into_owned();
        let mut args = vec!["bundle", "create", "-q", path.as_str()];
        args.extend_from_slice(revs);
        let result = self.git(&args).await?;
        let data = if result.ok {
            tokio::fs::read(&file)
                .await
                .map_err(|e| failed("package", &e.to_string()))
        } else {
            Err(failed("package", &result.stderr))
        };
        let _ = tokio::fs::remove_file(&file).await;
        data
    }

    /// As `bundle`, or None when the bundle would be over `limit` bytes. One that big
    /// is never finished on disk or read into memory.
    pub async fn bundle_within(
        &self,
        revs: &[&str],
        limit: usize,
    ) -> Result<Option<Vec<u8>>, ApiError> {
        let file = self.dir.join(format!("out-{}.bundle", Uuid::new_v4()));
        let path = file.to_string_lossy().into_owned();
        let mut args = vec!["bundle", "create", "-q", path.as_str()];
        args.extend_from_slice(revs);
        let result = self.git_within(&args, &[], Some(limit)).await;
        let size = tokio::fs::metadata(&file).await.map(|m| m.len()).ok();
        let data = match result {
            Err(error) => Err(error),
            Ok(result) if result.too_big => Ok(None),
            Ok(result) if !result.ok => Err(failed("package", &result.stderr)),
            Ok(_) if size.is_none_or(|size| size > limit as u64) => Ok(None),
            Ok(_) => tokio::fs::read(&file)
                .await
                .map(Some)
                .map_err(|e| failed("package", &e.to_string())),
        };
        let _ = tokio::fs::remove_file(&file).await;
        data
    }

    /// The files a stopped fetch left half written.
    async fn partial(&self) -> Vec<(PathBuf, u64)> {
        let mut found = Vec::new();
        let packs = self.dir.join("objects").join("pack");
        let Ok(mut entries) = tokio::fs::read_dir(&packs).await else {
            return found;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.file_name().to_string_lossy().starts_with("tmp_") {
                let size = entry.metadata().await.map_or(0, |m| m.len());
                found.push((entry.path(), size));
            }
        }
        found
    }

    /// The size of the largest file a stopped fetch left half written. Git does not
    /// always say that a pack it was receiving hit the size limit; the pack does.
    pub(crate) async fn partial_bytes(&self) -> u64 {
        let partial = self.partial().await;
        partial.iter().map(|(_, size)| *size).max().unwrap_or(0)
    }

    /// Removes what a stopped fetch left half written.
    pub(crate) async fn clear_partial(&self) {
        for (path, _) in self.partial().await {
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    /// The project's code as it is now, or an empty repository before the first sync.
    /// `db` is held until it is rebuilt; `open` holds no connection while git runs.
    pub async fn load(db: &mut PgConnection, project: Uuid) -> Result<Self, ApiError> {
        Self::rebuilt(Source::Held(db), project).await
    }

    /// As `load`, taking a connection from the pool for each read only.
    pub async fn open(pool: &PgPool, project: Uuid) -> Result<Self, ApiError> {
        Self::rebuilt(Source::Pool(pool), project).await
    }

    /// Reads the bundles one at a time, so that only one is in memory. The chain may
    /// be folded into one bundle meanwhile, and then it starts over.
    async fn rebuilt(mut source: Source<'_>, project: Uuid) -> Result<Self, ApiError> {
        'chain: for _ in 0..3 {
            let mut repo = Self::empty().await?;
            for (seq, tip) in source.chain(project).await? {
                let Some(data) = source.bundle(project, seq, &tip).await? else {
                    continue 'chain;
                };
                repo.fetch(&data, "+refs/heads/main:refs/heads/main")
                    .await?;
            }
            repo.main = repo.resolve("refs/heads/main").await?;
            return Ok(repo);
        }
        Err(ApiError::unavailable(
            "The project's code is changing. Try again in a moment",
        ))
    }

    pub async fn resolve(&self, rev: &str) -> Result<Option<String>, ApiError> {
        let out = self
            .git(&["rev-parse", "-q", "--verify", &format!("{rev}^{{commit}}")])
            .await?;
        Ok(out.ok.then(|| out.text().trim().to_owned()))
    }

    pub async fn count(&self, rev: &str) -> Result<i64, ApiError> {
        let out = self
            .git(&["rev-list", "--count", rev])
            .await?
            .check("read")?;
        Ok(out.text().trim().parse().unwrap_or(0))
    }

    /// Whether `sha` is in main's history.
    pub async fn on_main(&self, sha: &str) -> Result<bool, ApiError> {
        Ok(self.main.is_some()
            && self
                .git(&["merge-base", "--is-ancestor", sha, "main"])
                .await?
                .ok)
    }

    /// A commit on top of main that takes back what `sha` changed, as a bundle for
    /// `advance` (this copy's main moves to it). The later history stays as it is.
    pub async fn revert(&mut self, sha: &str, who: &Author) -> Result<Vec<u8>, ApiError> {
        let old = self.main.clone().ok_or_else(ApiError::not_found)?;
        let parents = self
            .git(&["rev-list", "--parents", "-n", "1", sha])
            .await?
            .check("read")?
            .text();
        let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
        let parent = match parents.as_slice() {
            [one] => *one,
            [] => {
                return Err(ApiError::bad(
                    "The first commit cannot be undone on its own. Undo later commits instead",
                ))
            }
            _ => return Err(ApiError::bad(
                "This commit combined two lines of work. Undo the commits it brought in instead",
            )),
        };
        let merged = self
            .git(&[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &format!("--merge-base={sha}"),
                "main",
                parent,
            ])
            .await?;
        if !merged.ok {
            return Err(ApiError::conflict(
                "Later commits changed the same lines, so this cannot be undone by itself",
            ));
        }
        let tree = merged.text().lines().next().unwrap_or("").trim().to_owned();
        let current = self.resolve_tree("main").await?;
        if tree == current {
            return Err(ApiError::bad("Its changes are already gone from the code"));
        }
        let subject = self
            .git(&["show", "-s", "--format=%s", sha])
            .await?
            .check("read")?
            .text();
        let message = format!(
            "Undo “{}”\n\nThis takes back commit {}.",
            subject.trim(),
            &sha[..sha.len().min(12)]
        );
        let env = [
            ("GIT_AUTHOR_NAME", who.name.as_str()),
            ("GIT_AUTHOR_EMAIL", who.email.as_str()),
            ("GIT_COMMITTER_NAME", who.name.as_str()),
            ("GIT_COMMITTER_EMAIL", who.email.as_str()),
        ];
        let commit = self
            .git_env(&["commit-tree", &tree, "-p", &old, "-m", &message], &env)
            .await?
            .check("save")?
            .text()
            .trim()
            .to_owned();
        self.git(&["update-ref", "refs/heads/main", &commit, &old])
            .await?
            .check("save")?;
        self.main = Some(commit);
        self.bundle(&["HEAD", &format!("^{old}")]).await
    }

    async fn resolve_tree(&self, rev: &str) -> Result<String, ApiError> {
        Ok(self
            .git(&["rev-parse", &format!("{rev}^{{tree}}")])
            .await?
            .check("read")?
            .text()
            .trim()
            .to_owned())
    }
}

/// What a sync from a workspace did to main.
pub enum Advance {
    /// Main is now `main`.
    Moved { main: String, commits: i64 },
    /// Someone synced first: main is `main`, which the workspace has to bring in.
    Stale { main: Option<String> },
}

/// Main as stored, with its commit count; None before the first sync.
pub async fn head(db: &mut PgConnection, project: Uuid) -> Result<Option<(String, i64)>, ApiError> {
    let row: Option<(Option<String>, i32)> =
        sqlx::query_as("SELECT main, commits FROM project_code WHERE project_id = $1")
            .bind(project)
            .fetch_optional(&mut *db)
            .await?;
    Ok(row.and_then(|(main, commits)| main.map(|m| (m, commits as i64))))
}

/// How many commits `tip` had when it was main, if it ever was.
pub async fn commits_at(
    db: &mut PgConnection,
    project: Uuid,
    tip: &str,
) -> Result<Option<i64>, ApiError> {
    let n: Option<i32> = sqlx::query_scalar(
        "SELECT commits FROM project_code_tips WHERE project_id = $1 AND tip = $2",
    )
    .bind(project)
    .bind(tip)
    .fetch_optional(&mut *db)
    .await?;
    Ok(n.map(i64::from))
}

/// Moves main to the tip of `bundle` (a workspace's commits on top of `expected`),
/// when main is still `expected` and the move only adds commits.
pub async fn advance(
    pool: &sqlx::PgPool,
    project: Uuid,
    user: Uuid,
    expected: Option<&str>,
    bundle: &[u8],
) -> Result<Advance, ApiError> {
    if bundle.len() > MAX_TRANSFER {
        return Err(ApiError::bad(
            "These changes are over 64 MB. Leave large data and build output out of the project",
        ));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO project_code (project_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    let (main, bytes): (Option<String>, i64) =
        sqlx::query_as("SELECT main, bytes FROM project_code WHERE project_id = $1 FOR UPDATE")
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
    if main.as_deref() != expected {
        return Ok(Advance::Stale { main });
    }
    let repo = Repo::load(&mut tx, project).await?;
    repo.fetch(bundle, "+HEAD:refs/heads/incoming").await?;
    let tip = repo
        .resolve("refs/heads/incoming")
        .await?
        .ok_or_else(|| failed("read", "bundle had no HEAD"))?;
    if let Some(old) = &main {
        let forward = repo
            .git(&["merge-base", "--is-ancestor", old, &tip])
            .await?
            .ok;
        if !forward {
            return Err(ApiError::conflict(
                "These changes do not include the project's latest code. Sync again to bring it in first",
            ));
        }
        if *old == tip {
            return Ok(Advance::Moved {
                main: tip,
                commits: repo.count("refs/heads/main").await?,
            });
        }
    }
    repo.git(&["update-ref", "refs/heads/main", &tip])
        .await?
        .check("save")?;
    let exclude = main.as_ref().map(|old| format!("^{old}"));
    let mut revs = vec!["main"];
    if let Some(exclude) = &exclude {
        revs.push(exclude);
    }
    let data = repo.bundle(&revs).await?;
    if bytes + data.len() as i64 > MAX_PROJECT_BYTES {
        return Err(ApiError::bad(
            "The project's code would pass 256 MB. Leave large data and build output out of it",
        ));
    }
    let commits = repo.count("refs/heads/main").await?;
    let seq: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM project_code_bundles WHERE project_id = $1",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO project_code_bundles (project_id, seq, tip, data) VALUES ($1,$2,$3,$4)",
    )
    .bind(project)
    .bind(seq)
    .bind(&tip)
    .bind(&data)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO project_code_tips (project_id, tip, commits) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(project)
        .bind(&tip)
        .bind(commits as i32)
        .execute(&mut *tx)
        .await?;
    let mut total = bytes + data.len() as i64;
    if i64::from(seq) >= COMPACT_AFTER {
        let full = repo.bundle(&["main"]).await?;
        sqlx::query("DELETE FROM project_code_bundles WHERE project_id = $1")
            .bind(project)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO project_code_bundles (project_id, seq, tip, data) VALUES ($1,1,$2,$3)",
        )
        .bind(project)
        .bind(&tip)
        .bind(&full)
        .execute(&mut *tx)
        .await?;
        total = full.len() as i64;
    }
    sqlx::query(
        "UPDATE project_code SET main = $2, commits = $3, bytes = $4, updated_at = NOW(), updated_by = $5 WHERE project_id = $1",
    )
    .bind(project)
    .bind(&tip)
    .bind(commits as i32)
    .bind(total)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Advance::Moved { main: tip, commits })
}
