//! A project linked to a GitHub repository. The link names one branch; Push sends the
//! project's main there and Pull brings the branch's new commits in, combining the two
//! when both moved. Each person acts on GitHub as themselves, with the account they
//! connected (see `github`); the project's owner makes and removes the link. Whether a
//! Sync goes on to GitHub is for whoever syncs to choose, since it goes as them.
//!
//! Chat never forces a branch. When GitHub has commits the project lacks, Push asks for
//! a Pull first; when the branch takes changes only through pull requests, or the two
//! sides changed the same lines, the project's code goes to a branch of its own and a
//! pull request is opened, to be settled on GitHub. A branch that got commits there
//! stays as it is, and the next pull request takes a new one.
//!
//! A person and a project each have one exchange with GitHub at a time, and only the
//! ones that move commits rebuild the project's repository.

use super::github::{self, Account};
use super::history::visible;
use super::repo::{self, Repo, MAX_TRANSFER};
use super::{author, export};
use crate::{
    auth::Identity,
    error,
    error::ApiError,
    sandbox::{Turn, Turns},
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

/// Where the linked branch is kept in the temporary repository after a fetch.
const TIP: &str = "refs/remotes/github/tip";
/// The most one fetch from GitHub may bring in.
const MAX_FETCH: usize = 3 * MAX_TRANSFER;
/// How many exchanges with GitHub run at once on this server: each rebuilds the
/// project's repository in the temporary folder.
static RUNNING: Semaphore = Semaphore::const_new(4);
/// One exchange at a time per person and per project, on this server.
static TURNS: LazyLock<Turns> = LazyLock::new(Turns::default);
/// How long a person's request waits for its turn, and a push after a Sync.
const WAIT: Duration = Duration::from_secs(30);
const WAIT_BEHIND: Duration = Duration::from_secs(10 * 60);
/// How often a push starts over because the project or the branch moved meanwhile.
const PUSH_TRIES: usize = 3;
/// The most branches Chat makes for one project's pull requests.
const PULL_BRANCHES: usize = 20;

fn busy() -> ApiError {
    ApiError::unavailable(
        "Chat is still busy with GitHub for you or this project. Try again in a moment",
    )
}

/// A person's turn and a project's, given up when dropped.
type Held = (Turn<'static>, Turn<'static>);

/// The person's turn, then the project's: always in this order. The link is read once
/// they are held, since whoever had them may have changed it.
async fn turns(user: Uuid, project: Uuid, wait: Duration) -> Result<Held, ApiError> {
    tokio::time::timeout(wait, async {
        let person = TURNS.take(&format!("person:{user}")).await;
        (person, TURNS.take(&format!("project:{project}")).await)
    })
    .await
    .map_err(|_| busy())
}

/// Room to rebuild a project's repository.
async fn room() -> Result<SemaphorePermit<'static>, ApiError> {
    tokio::time::timeout(WAIT, RUNNING.acquire())
        .await
        .map_err(|_| busy())?
        .map_err(|_| ApiError::internal())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{id}/code/link",
            put(link).patch(change).delete(unlink),
        )
        .route("/api/projects/{id}/code/link/check", post(check))
        .route("/api/projects/{id}/code/push", post(push))
        .route("/api/projects/{id}/code/pull", post(pull))
        .route("/api/projects/{id}/code/pull-request", post(pull_request))
        .route("/api/github/project", post(for_repository))
}

#[derive(sqlx::FromRow, Clone)]
pub(crate) struct Link {
    repo_id: i64,
    owner: String,
    name: String,
    branch: String,
    url: String,
    private: bool,
    /// Someone agreed to push to this public repository.
    public_ok: bool,
}

pub(crate) async fn load(pool: &PgPool, project: Uuid) -> Result<Option<Link>, ApiError> {
    Ok(sqlx::query_as(
        "SELECT repo_id, owner, name, branch, url, private, public_confirmed_at IS NOT NULL AS public_ok
         FROM project_code_links WHERE project_id = $1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?)
}

/// What a change to a loaded link's row asks for: that the project is linked to the same
/// branch of the same repository still. Turns hold only within one server, and removing
/// a link waits for none.
const SAME: &str = "project_id = $1 AND repo_id = $2 AND branch = $3";

/// The project was linked elsewhere, or its link removed, while someone worked with it.
fn moved(link: &Link) -> ApiError {
    ApiError::conflict(format!(
        "The project is no longer linked to {}/{}, branch {}",
        link.owner, link.name, link.branch
    ))
}

/// Asked just before commits go either way.
async fn still(pool: &PgPool, project: Uuid, link: &Link) -> Result<(), ApiError> {
    let same: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM project_code_links WHERE {SAME})"
    )))
    .bind(project)
    .bind(link.repo_id)
    .bind(&link.branch)
    .fetch_one(pool)
    .await?;
    match same {
        true => Ok(()),
        false => Err(moved(link)),
    }
}

/// Whether this person chose that their Syncs go on to the linked repository.
async fn pushes_syncs(
    pool: &PgPool,
    project: Uuid,
    user: Uuid,
    repository: i64,
) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM project_code_push_choices WHERE project_id = $1 AND owner_id = $2 AND repo_id = $3)",
    )
    .bind(project)
    .bind(user)
    .bind(repository)
    .fetch_one(pool)
    .await?)
}

/// The link as the Code tab and the Git tab show it: where it goes and how many
/// commits wait on each side, counted from the last look at GitHub plus what the
/// project gained since.
pub(crate) async fn view(
    pool: &PgPool,
    project: Uuid,
    viewer: Uuid,
) -> Result<Option<Value>, ApiError> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT l.owner, l.name, l.branch, l.url, l.private, l.remote_tip, l.checked_main, l.ahead, l.behind,
                l.checked_at, l.pushed_at, l.pulled_at, l.push_error, pc.main, COALESCE(pc.commits, 0) AS commits,
                t.commits AS checked_commits, p.owner_id = $2 AS mine,
                EXISTS (SELECT 1 FROM project_code_push_choices c
                    WHERE c.project_id = l.project_id AND c.owner_id = $2 AND c.repo_id = l.repo_id) AS auto_push
         FROM project_code_links l JOIN projects p ON p.id = l.project_id
         LEFT JOIN project_code pc ON pc.project_id = l.project_id
         LEFT JOIN project_code_tips t ON t.project_id = l.project_id AND t.tip = l.checked_main
         WHERE l.project_id = $1",
    )
    .bind(project)
    .bind(viewer)
    .fetch_optional(pool)
    .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let main: Option<String> = r.get("main");
    let checked: Option<String> = r.get("checked_main");
    let commits = i64::from(r.get::<i32, _>("commits"));
    let ahead = i64::from(r.get::<i32, _>("ahead"));
    let since = r.get::<Option<i32>, _>("checked_commits").map(i64::from);
    let to_push = match (&main, &checked) {
        (None, _) => 0,
        (Some(main), Some(checked)) if main == checked => ahead,
        (Some(_), Some(_)) => ahead + since.map_or(0, |at| (commits - at).max(0)),
        (Some(_), None) => commits,
    };
    let (owner, name): (String, String) = (r.get("owner"), r.get("name"));
    type Time = Option<chrono::DateTime<chrono::Utc>>;
    Ok(Some(json!({
        "repository": format!("{owner}/{name}"),
        "owner": owner, "name": name,
        "branch": r.get::<String,_>("branch"),
        "url": r.get::<String,_>("url"),
        "private": r.get::<bool,_>("private"),
        "autoPush": r.get::<bool,_>("auto_push"),
        "toPush": to_push,
        "toPull": r.get::<i32,_>("behind"),
        "remoteTip": r.get::<Option<String>,_>("remote_tip"),
        "checkedAt": r.get::<Time,_>("checked_at"),
        "pushedAt": r.get::<Time,_>("pushed_at"),
        "pulledAt": r.get::<Time,_>("pulled_at"),
        "pushError": r.get::<Option<String>,_>("push_error"),
        "mine": r.get::<bool,_>("mine"),
    })))
}

/// The project's name, for its owner; others who see it are told it is the owner's
/// to do.
async fn owned(pool: &PgPool, user: Uuid, project: Uuid) -> Result<String, ApiError> {
    let name = visible(pool, user, project).await?;
    let mine: bool = sqlx::query_scalar("SELECT owner_id = $2 FROM projects WHERE id = $1")
        .bind(project)
        .bind(user)
        .fetch_one(pool)
        .await?;
    if !mine {
        return Err(ApiError::denied(
            "Only the project's owner can change its link to GitHub",
        ));
    }
    Ok(name)
}

/// A repository as GitHub's API describes it.
struct Info {
    id: i64,
    owner: String,
    name: String,
    default_branch: String,
    url: String,
    private: bool,
}

fn info(r: &Value) -> Option<Info> {
    let (owner, name) = r["full_name"].as_str()?.split_once('/')?;
    if !valid_name(owner, 100) || !valid_name(name, 100) {
        return None;
    }
    Some(Info {
        id: r["id"].as_i64()?,
        owner: owner.to_owned(),
        name: name.to_owned(),
        default_branch: r["default_branch"]
            .as_str()
            .filter(|b| valid_branch(b))
            .unwrap_or("main")
            .to_owned(),
        url: github::page(&r["html_url"])
            .unwrap_or_else(|| format!("{}/{owner}/{name}", github::web())),
        private: r["private"].as_bool().unwrap_or(true),
    })
}

pub(crate) fn valid_name(name: &str, max: usize) -> bool {
    !name.is_empty()
        && name.len() <= max
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A branch name git and GitHub both take, with nothing a command line could read
/// as an option or a refspec.
pub(crate) fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.ends_with(".lock")
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

/// "owner/name" from what a person typed or pasted: that, or the repository's
/// address on GitHub.
fn repository_name(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim().trim_end_matches('/');
    let web = github::web();
    let rest = raw
        .strip_prefix(&format!("{web}/"))
        .or_else(|| raw.strip_prefix("https://github.com/"))
        .or_else(|| raw.strip_prefix("github.com/"))
        .unwrap_or(raw);
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, name) = rest.split_once('/')?;
    (valid_name(owner, 100) && valid_name(name, 100)).then(|| (owner.to_owned(), name.to_owned()))
}

/// How git reaches a repository as the person: its address and, in the environment
/// so it never shows on a command line, their token.
struct Remote {
    address: String,
    config: Vec<(String, String)>,
    secrets: Vec<String>,
}

impl Remote {
    fn new(owner: &str, name: &str, token: &str) -> Self {
        let basic = STANDARD.encode(format!("x-access-token:{token}"));
        Self {
            address: format!("{}/{owner}/{name}.git", github::git()),
            config: vec![
                (
                    "http.extraHeader".into(),
                    format!("Authorization: Basic {basic}"),
                ),
                ("http.followRedirects".into(), "false".into()),
            ],
            secrets: vec![token.to_owned(), basic],
        }
    }

    fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), self.config.len().to_string())];
        for (i, (key, value)) in self.config.iter().enumerate() {
            env.push((format!("GIT_CONFIG_KEY_{i}"), key.clone()));
            env.push((format!("GIT_CONFIG_VALUE_{i}"), value.clone()));
        }
        env
    }

    /// What git said, without the token.
    fn clean(&self, said: &str) -> String {
        self.secrets.iter().fold(said.to_owned(), |text, secret| {
            text.replace(secret, "[token]")
        })
    }

    async fn git(
        &self,
        repo: &Repo,
        args: &[&str],
        limit: Option<usize>,
    ) -> Result<repo::Output, ApiError> {
        let env = self.env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut all = vec!["-c", "protocol.https.allow=always"];
        all.extend_from_slice(args);
        repo.git_within(&all, &env, limit).await
    }
}

fn refused(said: &str) -> bool {
    let said = said.to_lowercase();
    [
        "authentication failed",
        "could not read username",
        "403",
        "401",
        "not found",
        "does not appear to be a git repository",
        "permission",
        "denied",
    ]
    .iter()
    .any(|sign| said.contains(sign))
}

/// The branches on GitHub that match `pattern`, by name, with their tips. `at` is any
/// repository to run git in; nothing is fetched.
async fn branches(
    at: &Repo,
    remote: &Remote,
    link: &Link,
    pattern: &str,
) -> Result<HashMap<String, String>, ApiError> {
    let pattern = format!("refs/heads/{pattern}");
    let out = remote
        .git(at, &["ls-remote", "-q", &remote.address, &pattern], None)
        .await?;
    if !out.ok {
        return Err(unread(&remote.clean(&out.stderr), link));
    }
    Ok(out
        .text()
        .lines()
        .filter_map(|line| {
            let (sha, name) = line.split_once('\t')?;
            let name = name.trim().strip_prefix("refs/heads/")?;
            (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (name.to_owned(), sha.to_owned()))
        })
        .collect())
}

/// The linked branch's tip on GitHub, or None when GitHub has no such branch yet, as
/// in a repository that is still empty.
async fn remote_tip(at: &Repo, remote: &Remote, link: &Link) -> Result<Option<String>, ApiError> {
    Ok(branches(at, remote, link, &link.branch)
        .await?
        .remove(&link.branch))
}

/// Why the repository on GitHub could not be read, from what git said.
fn unread(said: &str, link: &Link) -> ApiError {
    tracing::info!(repository = %format!("{}/{}", link.owner, link.name), said = %said.trim(), "could not read from GitHub");
    if refused(said) {
        ApiError::bad(format!(
            "GitHub would not let you read {}/{}. {}",
            link.owner, link.name, REACH_HINT
        ))
    } else {
        ApiError::upstream("Could not reach the repository on GitHub")
    }
}

/// Puts the linked branch as it is on GitHub at `TIP` in `repo`, fetching only what
/// the project does not have. None when GitHub has no such branch.
async fn fetch_tip(repo: &Repo, remote: &Remote, link: &Link) -> Result<Option<String>, ApiError> {
    let Some(tip) = remote_tip(repo, remote, link).await? else {
        return Ok(None);
    };
    if repo.resolve(&tip).await?.is_some() {
        repo.git(&["update-ref", TIP, &tip]).await?.check("read")?;
        return Ok(Some(tip));
    }
    let refspec = format!("+refs/heads/{}:{TIP}", link.branch);
    let out = remote
        .git(
            repo,
            &[
                "-c",
                "fetch.unpackLimit=1",
                "fetch",
                "-q",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                &remote.address,
                &refspec,
            ],
            Some(MAX_FETCH),
        )
        .await?;
    if out.ok {
        return repo.resolve(TIP).await;
    }
    if out.too_big || repo.partial_bytes().await >= MAX_FETCH as u64 {
        return Err(ApiError::bad(
            "GitHub has more new history there than a project keeps (64 MB at a time)",
        ));
    }
    let said = remote.clean(&out.stderr);
    if said.to_lowercase().contains("couldn't find remote ref") {
        return Ok(None);
    }
    Err(unread(&said, link))
}

const REACH_HINT: &str = "Check that your GitHub account can use it, and that this server's GitHub App was given the repository";

/// How the project's main and the branch on GitHub stand to each other.
struct Seen {
    tip: Option<String>,
    /// Commits only the project has, and commits only GitHub has.
    ahead: i64,
    behind: i64,
    /// Whether the two share any history.
    related: bool,
}

async fn compare(repo: &Repo, tip: Option<String>) -> Result<Seen, ApiError> {
    let (ahead, behind, related) = match (&repo.main, &tip) {
        (None, None) => (0, 0, true),
        (Some(_), None) => (repo.count("main").await?, 0, true),
        (None, Some(_)) => (0, repo.count(TIP).await?, true),
        (Some(_), Some(_)) => {
            let related = repo.git(&["merge-base", "main", TIP]).await?.ok;
            let out = repo
                .git(&[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("main...{TIP}"),
                ])
                .await?
                .check("read")?
                .text();
            let mut counts = out
                .split_whitespace()
                .map(|n| n.parse::<i64>().unwrap_or(0));
            (
                counts.next().unwrap_or(0),
                counts.next().unwrap_or(0),
                related,
            )
        }
    };
    Ok(Seen {
        tip,
        ahead,
        behind,
        related,
    })
}

fn other_history() -> ApiError {
    ApiError::conflict(
        "That repository has other history. Link an empty repository, or one this project's code came from",
    )
}

/// Keeps what a look at GitHub found, unless the project's main or its link moved on
/// since: whoever moved it looks again. With nothing left to send or bring in, an earlier
/// push that failed no longer matters.
async fn record(
    pool: &PgPool,
    project: Uuid,
    link: &Link,
    main: Option<&str>,
    seen: &Seen,
) -> Result<(), ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE project_code_links SET remote_tip = $4, checked_main = $5, ahead = $6, behind = $7, checked_at = NOW(),
            push_error = CASE WHEN $6 = 0 AND $7 = 0 THEN NULL ELSE push_error END
        WHERE {SAME} AND (SELECT main FROM project_code WHERE project_id = $1) IS NOT DISTINCT FROM $5")))
        .bind(project)
        .bind(link.repo_id)
        .bind(&link.branch)
        .bind(&seen.tip)
        .bind(main)
        .bind(seen.ahead.min(i64::from(i32::MAX)) as i32)
        .bind(seen.behind.min(i64::from(i32::MAX)) as i32)
        .execute(pool)
        .await?;
    Ok(())
}

/// The project's main as stored.
async fn main_now(pool: &PgPool, project: Uuid) -> Result<Option<String>, ApiError> {
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT main FROM project_code WHERE project_id = $1")
            .bind(project)
            .fetch_optional(pool)
            .await?;
    Ok(row.flatten())
}

/// Someone agreed that this public repository gets the project's code.
async fn agree(pool: &PgPool, project: Uuid, link: &Link) -> Result<(), ApiError> {
    let agreed = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE project_code_links SET public_confirmed_at = NOW() WHERE {SAME} AND NOT private"
    )))
    .bind(project)
    .bind(link.repo_id)
    .bind(&link.branch)
    .execute(pool)
    .await?;
    match agreed.rows_affected() {
        0 => Err(moved(link)),
        _ => Ok(()),
    }
}

/// Before the first push to a public repository someone agrees to it, once.
async fn may_publish(
    pool: &PgPool,
    project: Uuid,
    link: &Link,
    agreed: bool,
) -> Result<(), ApiError> {
    if link.private || link.public_ok {
        return Ok(());
    }
    if !agreed {
        return Err(ApiError::conflict(format!(
            "{}/{} is public: everyone can read the code pushed there, and its whole history",
            link.owner, link.name
        ))
        .with_code(error::code::GITHUB_PUBLIC));
    }
    agree(pool, project, link).await
}

/// What a request that sends code to GitHub may carry.
#[derive(Deserialize, Default)]
struct Agreed {
    /// The person knows that the repository is public.
    #[serde(default)]
    public: bool,
}

/// The linked repository as it is on GitHub now. A repository that was renamed or
/// moved is followed by its id, and the link takes its new name. One that became public
/// is no longer pushed to after a Sync, by anyone, until they say so again.
async fn current(
    pool: &PgPool,
    project: Uuid,
    link: &mut Link,
    account: &Account,
) -> Result<(), ApiError> {
    let (status, said) = account
        .api
        .get(&format!("/repositories/{}", link.repo_id))
        .await?;
    match status {
        200 => {}
        401 => {
            return Err(github::connect_first(
                "GitHub no longer accepts your connection. Connect GitHub again",
            ))
        }
        403 | 404 => {
            return Err(ApiError::bad(format!(
                "GitHub would not show you {}/{}. {}",
                link.owner, link.name, REACH_HINT
            )))
        }
        _ => {
            return Err(ApiError::upstream(
                "GitHub could not look up the repository",
            ))
        }
    }
    let now = info(&said).ok_or_else(|| ApiError::upstream("GitHub sent an unexpected answer"))?;
    if now.owner != link.owner
        || now.name != link.name
        || now.url != link.url
        || now.private != link.private
    {
        let opened = link.private && !now.private;
        let mut tx = pool.begin().await?;
        let same = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE project_code_links SET owner = $4, name = $5, url = $6, private = $7,
                push_error = CASE WHEN $8 AND EXISTS (SELECT 1 FROM project_code_push_choices WHERE project_id = $1 AND repo_id = $2) THEN 'The repository is public now, so pushing after a Sync was turned off for everyone. Turn it on again for yours if you want that' ELSE push_error END,
                public_confirmed_at = CASE WHEN $7 OR $8 THEN NULL ELSE public_confirmed_at END
            WHERE {SAME}")))
            .bind(project)
            .bind(link.repo_id)
            .bind(&link.branch)
            .bind(&now.owner)
            .bind(&now.name)
            .bind(&now.url)
            .bind(now.private)
            .bind(opened)
            .execute(&mut *tx)
            .await?;
        if same.rows_affected() == 0 {
            return Err(moved(link));
        }
        if opened {
            sqlx::query("DELETE FROM project_code_push_choices WHERE project_id = $1")
                .bind(project)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        link.owner = now.owner;
        link.name = now.name;
        link.url = now.url;
        link.public_ok &= !opened;
        link.private = now.private;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateInput {
    /// An organization, or the person's own account when missing.
    owner: Option<String>,
    name: String,
    private: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkInput {
    /// "owner/name", or the repository's address.
    repository: Option<String>,
    /// A new repository to make and link.
    create: Option<CreateInput>,
    /// The branch to link; the repository's default when missing.
    branch: Option<String>,
}

async fn find(account: &Account, owner: &str, name: &str) -> Result<Option<Info>, ApiError> {
    let (status, said) = account.api.get(&format!("/repos/{owner}/{name}")).await?;
    match status {
        200 => Ok(Some(info(&said).ok_or_else(|| {
            ApiError::upstream("GitHub sent an unexpected answer")
        })?)),
        401 => Err(github::connect_first(
            "GitHub no longer accepts your connection. Connect GitHub again",
        )),
        403 | 404 | 301 => Ok(None),
        _ => Err(ApiError::upstream(
            "GitHub could not look up that repository",
        )),
    }
}

/// Makes a repository for the person, in their account or an organization. With
/// the app, a new repository is also given to the app where its installation covers
/// chosen repositories only.
async fn create(
    s: &AppState,
    account: &Account,
    input: &CreateInput,
    description: &str,
) -> Result<Info, ApiError> {
    if !valid_name(&input.name, 100) {
        return Err(ApiError::bad(
            "Repository names use letters, numbers, - _ and .",
        ));
    }
    let owner = input
        .owner
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty() && !o.eq_ignore_ascii_case(&account.login));
    if owner.is_some_and(|o| !github::valid_login(o)) {
        return Err(ApiError::bad(
            "That is not a GitHub account or organization",
        ));
    }
    let path = match owner {
        Some(org) => format!("/orgs/{org}/repos"),
        None => "/user/repos".to_owned(),
    };
    let body = json!({"name": input.name, "private": input.private.unwrap_or(true), "description": description});
    let (status, said) = account
        .api
        .send(reqwest::Method::POST, &path, Some(&body))
        .await?;
    let place = owner.unwrap_or(&account.login);
    let made = match status {
        201 => info(&said).ok_or_else(|| ApiError::upstream("GitHub sent an unexpected answer"))?,
        401 => {
            return Err(github::connect_first(
                "GitHub no longer accepts your connection. Connect GitHub again",
            ))
        }
        422 => {
            return Err(ApiError::bad(format!(
                "GitHub would not create {place}/{}. If it exists already, pick it from the list instead",
                input.name
            )))
        }
        403 | 404 => {
            tracing::info!(status, detail = %said["message"].as_str().unwrap_or(""), "GitHub refused to create a repository");
            let app = github::app(s).await?;
            return Err(ApiError::bad(match app {
                    Some(app) if !app.creates_repositories => format!(
                        "This server's GitHub App was not given the permission to create repositories. Create {place}/{} on GitHub, give the app access to it, then pick it here",
                        input.name
                    ),
                    _ => format!(
                        "GitHub would not let Chat create a repository in {place}. Add this server's GitHub App to that account first, or create the repository on GitHub and pick it here"
                    ),
            }));
        }
        _ => return Err(ApiError::upstream("GitHub could not create the repository")),
    };
    if !matches!(find(account, &made.owner, &made.name).await, Ok(Some(_))) {
        // The installation covers chosen repositories: add this one to them.
        // The repository exists whatever GitHub says here, so nothing fails from now on.
        let installation = github::installations(&account.api)
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|i| {
                i["login"]
                    .as_str()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&made.owner))
            })
            .and_then(|i| i["id"].as_i64());
        if let Some(installation) = installation {
            let _ = account
                .api
                .send(
                    reqwest::Method::PUT,
                    &format!(
                        "/user/installations/{installation}/repositories/{}",
                        made.id
                    ),
                    None,
                )
                .await;
        }
    }
    Ok(made)
}

/// The repository a link names: one GitHub has, or a new one made now.
async fn resolve(
    s: &AppState,
    account: &Account,
    body: &LinkInput,
    description: &str,
) -> Result<(Info, bool), ApiError> {
    if body
        .branch
        .as_deref()
        .is_some_and(|b| !valid_branch(b.trim()))
    {
        return Err(ApiError::bad("That is not a branch name"));
    }
    match (&body.repository, &body.create) {
        (Some(raw), None) => {
            let (owner, name) = repository_name(raw).ok_or_else(|| {
                ApiError::bad("Name the repository as owner/name, or paste its address on GitHub")
            })?;
            let found = find(account, &owner, &name).await?.ok_or_else(|| {
                ApiError::bad(format!(
                    "GitHub has no repository {owner}/{name} that you can reach from here. {}",
                    REACH_HINT
                ))
            })?;
            Ok((found, false))
        }
        (None, Some(new)) => Ok((create(s, account, new, description).await?, true)),
        _ => Err(ApiError::bad(
            "Choose a repository, or name a new one to create",
        )),
    }
}

/// Ties the project to the repository after a look at how the two stand. A new
/// repository gets the project's code at once, and a project without code takes the
/// repository's. Answers how many commits it took. The caller has the turns.
async fn attach(
    s: &AppState,
    user: &Identity,
    id: Uuid,
    account: &Account,
    found: &Info,
    branch: Option<&str>,
    created: bool,
) -> Result<i64, ApiError> {
    let pool = &s.store.pool;
    let link = Link {
        repo_id: found.id,
        owner: found.owner.clone(),
        name: found.name.clone(),
        branch: branch
            .map(str::trim)
            .unwrap_or(&found.default_branch)
            .to_owned(),
        url: found.url.clone(),
        private: found.private,
        // Making a public repository for the project says so already.
        public_ok: created && !found.private,
    };
    let room = room().await?;
    let repo = Repo::open(pool, id).await?;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = match created {
        true => None,
        false => fetch_tip(&repo, &remote, &link).await?,
    };
    let seen = compare(&repo, tip).await?;
    if !seen.related {
        return Err(other_history());
    }
    // A link to another repository starts over; the same one keeps its settings.
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO project_code_links(project_id,repo_id,owner,name,branch,url,private,linked_by,public_confirmed_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,CASE WHEN $9 THEN NOW() END)
        ON CONFLICT (project_id) DO UPDATE SET repo_id=$2, owner=$3, name=$4, branch=$5, url=$6, private=$7, linked_by=$8, linked_at=NOW(),
            public_confirmed_at = CASE WHEN $9 THEN NOW() WHEN project_code_links.repo_id = $2 AND NOT $7 THEN project_code_links.public_confirmed_at END,
            push_error=NULL, pushed_at=NULL, pulled_at=NULL")
        .bind(id)
        .bind(found.id)
        .bind(&found.owner)
        .bind(&found.name)
        .bind(&link.branch)
        .bind(&found.url)
        .bind(found.private)
        .bind(user.id)
        .bind(link.public_ok)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM project_code_push_choices c USING project_code_links l
         WHERE c.project_id = $1 AND l.project_id = $1
            AND (c.repo_id <> l.repo_id OR NOT (l.private OR l.public_confirmed_at IS NOT NULL))",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    record(pool, id, &link, repo.main.as_deref(), &seen).await?;
    if created && seen.ahead > 0 {
        drop((repo, room));
        push_now(s, user, id, &link, account, false).await?;
    } else if repo.main.is_none() && seen.behind > 0 {
        let pulled = bring_in(s, user, id, &link, repo, seen).await?;
        return Ok(pulled["pulled"].as_i64().unwrap_or(0));
    }
    Ok(0)
}

/// Runs work a person asked for to its end, also when their request is gone: a first
/// import takes minutes, and one cut off halfway would leave a project without code.
async fn finish<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::spawn(work).await.map_err(|_| ApiError::internal())?
}

/// Links the project to a repository, new or existing.
async fn link(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<LinkInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let project_name = owned(&s.store.pool, user.id, id).await?;
    finish(async move {
        let account = github::account(&s, user.id).await?;
        let _turns = turns(user.id, id, WAIT).await?;
        let (found, created) = resolve(&s, &account, &body, &project_name).await?;
        let branch = body.branch.as_deref();
        let pulled = attach(&s, &user, id, &account, &found, branch, created).await?;
        Ok(Json(
            json!({"link": view(&s.store.pool, id, user.id).await?, "created": created, "pulled": pulled}),
        ))
    })
    .await
}

/// The project a chat works on a repository in: the person's project that is linked
/// to it already, or a new one named after the repository, linked to it and holding
/// its code. The chat's repository picker asks for it, then puts the chat there.
async fn for_repository(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<LinkInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    finish(project_for(s, user, body)).await
}

async fn project_for(
    s: AppState,
    user: Identity,
    body: LinkInput,
) -> Result<Json<Value>, ApiError> {
    let pool = &s.store.pool;
    let account = github::account(&s, user.id).await?;
    let (found, created) = resolve(&s, &account, &body, "").await?;
    let branch = body.branch.as_deref().map(str::trim);
    // One of the person's own first, then one shared with them.
    let existing: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT p.id FROM project_code_links l JOIN projects p ON p.id = l.project_id
         WHERE l.repo_id = $2 AND ($3::text IS NULL OR l.branch = $3) AND {}
         ORDER BY p.owner_id = $1 DESC, l.linked_at LIMIT 1",
        crate::projects::VISIBLE
    )))
    .bind(user.id)
    .bind(found.id)
    .bind(branch)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = existing {
        let name = visible(pool, user.id, id).await?;
        // A first import that was cut off left the project without its code.
        let mut pulled = 0;
        if main_now(pool, id).await?.is_none() {
            let _turns = turns(user.id, id, WAIT).await?;
            if let Some(link) = load(pool, id).await? {
                match pull_now(&s, &user, id, &link, &account).await {
                    Ok(done) => pulled = done["pulled"].as_i64().unwrap_or(0),
                    // Another import got there first.
                    Err(_) if main_now(pool, id).await?.is_some() => {}
                    Err(e) => return Err(e),
                }
            }
        }
        return Ok(Json(json!({
            "project": {"id": id, "name": name},
            "link": view(pool, id, user.id).await?,
            "made": false, "created": false, "pulled": pulled,
        })));
    }
    let id = crate::projects::start(
        pool,
        user.id,
        &found.name,
        &format!("Works on {}/{} on GitHub.", found.owner, found.name),
    )
    .await?;
    let filled = async {
        let _turns = turns(user.id, id, WAIT).await?;
        attach(&s, &user, id, &account, &found, branch, created).await
    }
    .await;
    let pulled = match filled {
        Ok(pulled) => pulled,
        Err(e) => {
            // Nothing is kept of a project that could not take the repository.
            let _ = sqlx::query("DELETE FROM projects WHERE id = $1 AND owner_id = $2")
                .bind(id)
                .bind(user.id)
                .execute(pool)
                .await;
            return Err(e);
        }
    };
    Ok(Json(json!({
        "project": {"id": id, "name": found.name},
        "link": view(pool, id, user.id).await?,
        "made": true, "created": created, "pulled": pulled,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChangeInput {
    auto_push: bool,
    /// The person knows that the repository is public.
    #[serde(default)]
    public: bool,
}

/// Turns pushing after a Sync on or off for the person who asks, whoever's project it is:
/// their Syncs go to GitHub as them.
async fn change(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<ChangeInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    visible(pool, user.id, id).await?;
    let link = load(pool, id).await?.ok_or_else(ApiError::not_found)?;
    if body.auto_push {
        github::account(&s, user.id).await?;
        may_publish(pool, id, &link, body.public).await?;
        let chosen = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO project_code_push_choices(project_id, owner_id, repo_id)
             SELECT project_id, $4, repo_id FROM project_code_links
             WHERE {SAME} AND (private OR public_confirmed_at IS NOT NULL)
             ON CONFLICT (project_id, owner_id) DO UPDATE SET repo_id = EXCLUDED.repo_id, chosen_at = NOW()"
        )))
        .bind(id)
        .bind(link.repo_id)
        .bind(&link.branch)
        .bind(user.id)
        .execute(pool)
        .await?;
        if chosen.rows_affected() == 0 {
            return Err(moved(&link));
        }
    } else {
        sqlx::query(
            "DELETE FROM project_code_push_choices WHERE project_id = $1 AND owner_id = $2",
        )
        .bind(id)
        .bind(user.id)
        .execute(pool)
        .await?;
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE project_code_links SET push_error = NULL WHERE {SAME}"
    )))
    .bind(id)
    .bind(link.repo_id)
    .bind(&link.branch)
    .execute(pool)
    .await?;
    Ok(Json(json!({"link": view(pool, id, user.id).await?})))
}

/// Removes the link. The repository on GitHub and the project's code both stay as
/// they are. It waits for no turn: a push that has not begun sees that the link is gone.
async fn unlink(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    owned(&s.store.pool, user.id, id).await?;
    sqlx::query("DELETE FROM project_code_links WHERE project_id = $1")
        .bind(id)
        .execute(&s.store.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Everything an exchange with GitHub starts with: a member of the project and its
/// name, their GitHub account, the link as it is on GitHub now, and the turns.
struct Exchange {
    user: Identity,
    name: String,
    link: Link,
    account: Account,
    turns: Held,
}

async fn begin(s: &AppState, headers: &HeaderMap, project: Uuid) -> Result<Exchange, ApiError> {
    let user = s.auth.require(headers, true).await?;
    let pool = &s.store.pool;
    let name = visible(pool, user.id, project).await?;
    let turns = turns(user.id, project, WAIT).await?;
    let mut link = load(pool, project)
        .await?
        .ok_or_else(|| ApiError::bad("This project is not linked to a repository yet"))?;
    let account = github::account(s, user.id).await?;
    current(pool, project, &mut link, &account).await?;
    Ok(Exchange {
        user,
        name,
        link,
        account,
        turns,
    })
}

/// Looks at GitHub again: how many commits wait to be pushed and pulled. When neither
/// side moved since the last look, the project's repository is not needed.
async fn check(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let Exchange {
        user,
        link,
        account,
        turns: _turns,
        ..
    } = begin(&s, &headers, id).await?;
    let pool = &s.store.pool;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = remote_tip(&Repo::empty().await?, &remote, &link).await?;
    let same = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE project_code_links SET checked_at = NOW() WHERE {SAME} AND checked_at IS NOT NULL
            AND remote_tip IS NOT DISTINCT FROM $4
            AND checked_main IS NOT DISTINCT FROM (SELECT main FROM project_code WHERE project_id = $1)",
    )))
    .bind(id)
    .bind(link.repo_id)
    .bind(&link.branch)
    .bind(&tip)
    .execute(pool)
    .await?;
    if same.rows_affected() == 0 {
        let _room = room().await?;
        let repo = Repo::open(pool, id).await?;
        let tip = fetch_tip(&repo, &remote, &link).await?;
        let seen = compare(&repo, tip).await?;
        record(pool, id, &link, repo.main.as_deref(), &seen).await?;
    }
    Ok(Json(json!({"link": view(pool, id, user.id).await?})))
}

/// What GitHub's own messages in a refused push say, one per line, without the
/// decoration git and GitHub put around them.
fn remarks(said: &str) -> impl Iterator<Item = &str> {
    said.lines()
        .filter_map(|line| line.trim().strip_prefix("remote:"))
        .map(|line| line.trim().trim_start_matches("- ").trim())
}

/// Where GitHub found a secret: "README.md:4 in commit 8728dbe", at most three.
fn secrets_at(said: &str) -> Vec<String> {
    let clip = |text: &str, n: usize| -> String {
        text.trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(n)
            .collect()
    };
    let mut commit = String::new();
    let mut found = Vec::new();
    for line in remarks(said) {
        if let Some(sha) = line.strip_prefix("commit:") {
            commit = clip(sha, 7);
        } else if let Some(path) = line.strip_prefix("path:") {
            found.push(format!("{} in commit {commit}", clip(path, 60)));
        }
    }
    found.truncate(3);
    found
}

/// What a refused push to `branch` means, from what git said. A pull request is offered
/// only where one would go through.
fn push_refusal(said: &str, link: &Link, branch: &str) -> ApiError {
    let lower = said.to_lowercase();
    let at = format!("{}/{}", link.owner, link.name);
    let ruled = lower.contains("gh013") || lower.contains("rule violations");
    // First: the rest of this message can name workflows, permissions and rules too.
    if lower.contains("push protection") || lower.contains("cannot contain secrets") {
        let places = secrets_at(said);
        let place = match places.is_empty() {
            true => String::new(),
            false => format!(" ({})", places.join(", ")),
        };
        ApiError::bad(format!(
            "GitHub found a secret in the code and refused the push{place}. Revoke that key where it was made. It stays in the project's history, so GitHub refuses until it is allowed there"
        ))
    } else if lower.contains("workflow")
        && (lower.contains("refusing to allow") || lower.contains("permission"))
    {
        ApiError::bad(
            "GitHub refused the push because it changes files under .github/workflows, and this server's GitHub App may not change workflows",
        )
    } else if branch == link.branch
        && (lower.contains("through a pull request")
            || (!ruled && (lower.contains("protected branch") || lower.contains("gh006"))))
    {
        ApiError::conflict(format!(
            "GitHub takes changes to {branch} only through pull requests. Open a pull request instead"
        ))
        .with_code(error::code::GITHUB_PROTECTED)
    } else if ruled || lower.contains("protected branch") || lower.contains("gh006") {
        let why = remarks(said)
            .skip_while(|line| !line.to_lowercase().contains("violations found"))
            .skip(1)
            .find(|line| line.len() > 8 && !line.starts_with("Review all") && !line.contains("://"))
            .map(|line| {
                let why: String = line.chars().filter(|c| !c.is_control()).take(120).collect();
                format!(": {}", why.trim_end_matches('.'))
            })
            .unwrap_or_default();
        ApiError::bad(format!("A rule of {at} refused the push to {branch}{why}"))
    } else if lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("rejected")
    {
        ApiError::conflict(format!(
            "GitHub has commits in {at} that this project does not have. Pull them first"
        ))
        .with_code(error::code::GITHUB_BEHIND)
    } else if refused(said) {
        ApiError::bad(format!(
            "GitHub would not let you push to {at}. Your GitHub account needs write access to it, and this server's GitHub App has to be given the repository"
        ))
    } else {
        ApiError::upstream("Could not push to GitHub")
    }
}

/// Whether the push would change what GitHub runs by itself.
async fn changes_actions(repo: &Repo, tip: Option<&str>) -> Result<bool, ApiError> {
    let out = match tip {
        Some(tip) => {
            repo.git(&["diff", "--name-only", tip, "main", "--", ".github"])
                .await?
        }
        None => {
            repo.git(&["ls-tree", "-r", "--name-only", "main", "--", ".github"])
                .await?
        }
    };
    Ok(!out.check("read")?.text().trim().is_empty())
}

fn no_code() -> ApiError {
    ApiError::bad("There is no code to push yet. Sync from a chat first")
}

/// Sends the project's main to the linked branch, when GitHub has nothing the
/// project lacks. Answers how many commits went. `auto` is a push nobody pressed: it
/// does not send changes to what GitHub runs by itself. The caller has the turns; when
/// the project or the branch moves meanwhile (another server's Sync or push), it looks
/// again. When the link changed after the push began, the answer carries a `notice`: the
/// commits are on GitHub all the same.
async fn push_now(
    s: &AppState,
    user: &Identity,
    project: Uuid,
    link: &Link,
    account: &Account,
    auto: bool,
) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let done = |main: String, sent: i64| async move {
        let kept = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE project_code_links SET remote_tip = $4, checked_main = $4, ahead = 0, behind = 0, checked_at = NOW(), pushed_at = NOW(), pushed_by = $5, push_error = NULL WHERE {SAME}")))
            .bind(project)
            .bind(link.repo_id)
            .bind(&link.branch)
            .bind(&main)
            .bind(user.id)
            .execute(pool)
            .await?;
        let mut out = json!({"pushed": sent, "sha": main});
        if kept.rows_affected() == 0 {
            out["notice"] = json!(format!(
                "The code went to {}/{}, but the project is no longer linked there",
                link.owner, link.name
            ));
        }
        Ok(out)
    };
    let mut tries = 0;
    loop {
        tries += 1;
        let main = main_now(pool, project).await?.ok_or_else(no_code)?;
        if remote_tip(&Repo::empty().await?, &remote, link)
            .await?
            .as_ref()
            == Some(&main)
        {
            return done(main, 0).await;
        }
        let _room = room().await?;
        let repo = Repo::open(pool, project).await?;
        let main = repo.main.clone().ok_or_else(no_code)?;
        let tip = fetch_tip(&repo, &remote, link).await?;
        let seen = compare(&repo, tip).await?;
        if !seen.related {
            return Err(other_history());
        }
        record(pool, project, link, Some(&main), &seen).await?;
        if seen.behind > 0 {
            if tries < PUSH_TRIES && main_now(pool, project).await?.as_ref() != Some(&main) {
                continue;
            }
            return Err(ApiError::conflict(format!(
                "GitHub has {} this project does not have. Pull {} first",
                plural(seen.behind, "commit"),
                if seen.behind == 1 { "it" } else { "them" }
            ))
            .with_code(error::code::GITHUB_BEHIND));
        }
        if seen.ahead > 0 {
            if auto && changes_actions(&repo, seen.tip.as_deref()).await? {
                return Err(ApiError::conflict(
                    "it changes files under .github, which decide what GitHub runs by itself. Look at them, then press Push",
                ));
            }
            still(pool, project, link).await?;
            let refspec = format!("refs/heads/main:refs/heads/{}", link.branch);
            let out = remote
                .git(&repo, &["push", "--quiet", &remote.address, &refspec], None)
                .await?;
            if !out.ok {
                let said = remote.clean(&out.stderr);
                tracing::info!(repository = %format!("{}/{}", link.owner, link.name), said = %said.trim(), "push to GitHub failed");
                let why = push_refusal(&said, link, &link.branch);
                // Someone else pushed between the look and the push.
                if why.code() == Some(error::code::GITHUB_BEHIND) && tries < PUSH_TRIES {
                    continue;
                }
                return Err(why);
            }
        }
        return done(main, seen.ahead).await;
    }
}

fn plural(n: i64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

async fn push(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(agreed): Query<Agreed>,
) -> Result<Json<Value>, ApiError> {
    let Exchange {
        user,
        link,
        account,
        turns: _turns,
        ..
    } = begin(&s, &headers, id).await?;
    may_publish(&s.store.pool, id, &link, agreed.public).await?;
    let mut out = push_now(&s, &user, id, &link, &account, false).await?;
    out["link"] = json!(view(&s.store.pool, id, user.id).await?);
    Ok(Json(out))
}

/// After a Sync moved the project's main: pushes it to the linked repository, as the
/// person who synced, when they chose that for it. For anyone else nothing happens and
/// nothing is said: the commits wait to be pushed. It runs on its own; why it did not go
/// through is kept on the link until a push does. Syncs that follow while one waits its
/// turn go with it.
pub fn after_sync(s: &AppState, user: &Identity, project: Uuid) {
    static NEXT: LazyLock<Mutex<HashSet<(Uuid, Uuid)>>> = LazyLock::new(Mutex::default);
    let key = (project, user.id);
    if !NEXT.lock().unwrap().insert(key) {
        return;
    }
    let (s, user) = (s.clone(), user.clone());
    tokio::spawn(async move {
        let pool = &s.store.pool;
        let turns = turns(user.id, project, WAIT_BEHIND).await;
        // From here on another Sync needs a push of its own.
        NEXT.lock().unwrap().remove(&key);
        let Ok(Some(mut link)) = load(pool, project).await else {
            return;
        };
        let chose = |repository| pushes_syncs(pool, project, user.id, repository);
        if !matches!(chose(link.repo_id).await, Ok(true)) {
            return;
        }
        let pushed = async {
            let _turns = turns?;
            let account = github::account(&s, user.id).await?;
            current(pool, project, &mut link, &account).await?;
            if !chose(link.repo_id).await? {
                // It became public, and the link says so now.
                return Ok(Value::Null);
            }
            may_publish(pool, project, &link, false).await?;
            push_now(&s, &user, project, &link, &account, true).await
        }
        .await;
        if let Err(error) = pushed {
            let why: String = error.1.chars().take(300).collect();
            let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE project_code_links SET push_error = $4 WHERE {SAME}"
            )))
            .bind(project)
            .bind(link.repo_id)
            .bind(&link.branch)
            .bind(why)
            .execute(pool)
            .await;
        }
    });
}

/// Brings the linked branch's new commits into the project. When the project moved
/// too, the two are combined in a commit of the person's, as a Sync combines a chat
/// with the project; when they changed the same lines it stops and names the files.
async fn pull(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let Exchange {
        user,
        link,
        account,
        turns,
        ..
    } = begin(&s, &headers, id).await?;
    finish(async move {
        let _turns = turns;
        Ok(Json(pull_now(&s, &user, id, &link, &account).await?))
    })
    .await
}

/// As `pull`, for a caller that has the turns.
async fn pull_now(
    s: &AppState,
    user: &Identity,
    id: Uuid,
    link: &Link,
    account: &Account,
) -> Result<Value, ApiError> {
    let _room = room().await?;
    let repo = Repo::open(&s.store.pool, id).await?;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = fetch_tip(&repo, &remote, link).await?;
    let seen = compare(&repo, tip).await?;
    if !seen.related {
        return Err(other_history());
    }
    bring_in(s, user, id, link, repo, seen).await
}

/// Moves the project's main to what `repo` holds of both sides: the project's code and,
/// at `TIP`, the linked branch.
async fn bring_in(
    s: &AppState,
    user: &Identity,
    id: Uuid,
    link: &Link,
    repo: Repo,
    seen: Seen,
) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let old = repo.main.clone();
    let Some(tip) = seen.tip.clone().filter(|_| seen.behind > 0) else {
        record(pool, id, link, old.as_deref(), &seen).await?;
        return Ok(json!({"pulled": 0, "link": view(pool, id, user.id).await?}));
    };
    let who = author(user);
    let merged = seen.ahead > 0;
    let new = if merged {
        let out = repo
            .git(&[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                "main",
                TIP,
            ])
            .await?;
        let text = out.text();
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let tree = lines.next().unwrap_or("").to_owned();
        if !out.ok {
            if out.code != Some(1) {
                return Err(repo::failed("combine", &out.stderr));
            }
            record(pool, id, link, old.as_deref(), &seen).await?;
            let files: Vec<&str> = lines.collect();
            let named = match files.as_slice() {
                [] => "the same files".to_owned(),
                [one] => (*one).to_owned(),
                [a, b] => format!("{a} and {b}"),
                [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
            };
            return Err(ApiError::conflict(format!(
                "GitHub and this project both changed {named}. Open a pull request to combine them on GitHub, then pull"
            ))
            .with_code(error::code::GITHUB_CONFLICT));
        }
        let message = format!(
            "Bring in changes from GitHub\n\n{} from {}/{}, branch {}.",
            plural(seen.behind, "commit"),
            link.owner,
            link.name,
            link.branch
        );
        let env = [
            ("GIT_AUTHOR_NAME", who.name.as_str()),
            ("GIT_AUTHOR_EMAIL", who.email.as_str()),
            ("GIT_COMMITTER_NAME", who.name.as_str()),
            ("GIT_COMMITTER_EMAIL", who.email.as_str()),
        ];
        repo.git_env(
            &[
                "commit-tree",
                &tree,
                "-p",
                "main",
                "-p",
                TIP,
                "-m",
                &message,
            ],
            &env,
        )
        .await?
        .check("combine")?
        .text()
        .trim()
        .to_owned()
    } else {
        tip.clone()
    };
    repo.git(&["update-ref", "refs/heads/main", &new])
        .await?
        .check("save")?;
    let exclude = old.as_ref().map(|old| format!("^{old}"));
    let mut revs = vec!["HEAD"];
    if let Some(exclude) = &exclude {
        revs.push(exclude);
    }
    let bundle = repo
        .bundle_within(&revs, MAX_TRANSFER)
        .await?
        .ok_or_else(|| {
            ApiError::bad(
                "GitHub has more than 64 MB of new history there, more than a project takes at once",
            )
        })?;
    drop(repo);
    still(pool, id, link).await?;
    let (main, commits) = match repo::advance(pool, id, user.id, old.as_deref(), &bundle).await? {
        repo::Advance::Moved { main, commits } => (main, commits),
        repo::Advance::Stale { .. } => {
            return Err(ApiError::conflict(
                "Someone synced at the same moment. Pull again",
            ))
        }
    };
    let after = Seen {
        tip: Some(tip.clone()),
        ahead: if merged { seen.ahead + 1 } else { 0 },
        behind: 0,
        related: true,
    };
    record(pool, id, link, Some(&main), &after).await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE project_code_links SET pulled_at = NOW() WHERE {SAME}"
    )))
    .bind(id)
    .bind(link.repo_id)
    .bind(&link.branch)
    .execute(pool)
    .await?;
    if old.is_none() {
        // The project's code started here.
        sqlx::query("UPDATE project_code SET origin_url = $2, origin_sha = $3, origin_history = TRUE WHERE project_id = $1 AND origin_url IS NULL")
            .bind(id)
            .bind(format!("{}/{}/{}", github::web(), link.owner, link.name))
            .bind(&tip)
            .execute(pool)
            .await?;
    }
    Ok(json!({
        "pulled": seen.behind, "merged": merged, "sha": main, "commits": commits,
        "link": view(pool, id, user.id).await?,
    }))
}

/// The project's code on a branch of its own on GitHub, with a pull request into
/// the linked branch: for a branch that takes changes only that way, and for changes to
/// the same lines on both sides. Chat only ever adds to such a branch. One that holds
/// commits the project lacks (a conflict settled there, someone's fixes) stays as it
/// is, and the project's code goes to a new one.
async fn pull_request(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(agreed): Query<Agreed>,
) -> Result<Json<Value>, ApiError> {
    let Exchange {
        name: project_name,
        link,
        account,
        turns: _turns,
        ..
    } = begin(&s, &headers, id).await?;
    let pool = &s.store.pool;
    may_publish(pool, id, &link, agreed.public).await?;
    let room = room().await?;
    let repo = Repo::open(pool, id).await?;
    if repo.main.is_none() {
        return Err(no_code());
    }
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    // Two projects of the same name have a branch each.
    let base = format!(
        "chat/{}-{}",
        export::slug(&project_name),
        &id.simple().to_string()[..8]
    );
    let there = branches(&repo, &remote, &link, &format!("{base}*")).await?;
    let (mut head, mut left) = (None, None);
    for n in 1..=PULL_BRANCHES {
        let name = match n {
            1 => base.clone(),
            n => format!("{base}-{n}"),
        };
        let free = match there.get(&name) {
            None => true,
            Some(tip) => repo.on_main(tip).await?,
        };
        if name != link.branch && free {
            head = Some(name);
            break;
        }
        left = Some(name);
    }
    let head = head.ok_or_else(|| {
        ApiError::conflict(format!(
            "This project has {PULL_BRANCHES} branches on GitHub with commits of their own. Merge or delete some there first"
        ))
    })?;
    still(pool, id, &link).await?;
    // Without a +, GitHub refuses the push when the branch got commits meanwhile.
    let refspec = format!("refs/heads/main:refs/heads/{head}");
    let out = remote
        .git(&repo, &["push", "--quiet", &remote.address, &refspec], None)
        .await?;
    if !out.ok {
        let said = remote.clean(&out.stderr);
        tracing::info!(said = %said.trim(), "push of a pull request's branch failed");
        let why = push_refusal(&said, &link, &head);
        if why.code() == Some(error::code::GITHUB_BEHIND) {
            return Err(ApiError::conflict(format!(
                "Someone committed to {head} on GitHub at the same moment. Try again"
            )));
        }
        return Err(why);
    }
    drop((repo, room));
    let pulls = format!("/repos/{}/{}/pulls", link.owner, link.name);
    let body = json!({
        "title": project_name,
        "head": head,
        "base": link.branch,
        "body": format!("The code of the project “{project_name}”, to combine with `{}`.", link.branch),
    });
    let (status, said) = account
        .api
        .send(reqwest::Method::POST, &pulls, Some(&body))
        .await?;
    let web_address = |v: &Value| {
        github::page(&v["html_url"]).or_else(|| {
            Some(format!(
                "{}/{}/{}/pull/{}",
                github::web(),
                link.owner,
                link.name,
                v["number"].as_i64()?
            ))
        })
    };
    let (url, existing) = match status {
        201 => (web_address(&said), false),
        422 => {
            // One is open for this branch already; the push above updated it.
            let (_, open) = account
                .api
                .get(&format!(
                    "{pulls}?state=open&head={}:{head}&base={}",
                    link.owner, link.branch
                ))
                .await?;
            match open
                .as_array()
                .and_then(|list| list.first())
                .and_then(web_address)
            {
                Some(url) => (Some(url), true),
                None => {
                    let why = said["errors"][0]["message"]
                        .as_str()
                        .or(said["message"].as_str())
                        .unwrap_or("it gave no reason");
                    let why: String = why.chars().filter(|c| !c.is_control()).take(200).collect();
                    return Err(ApiError::bad(format!(
                        "GitHub would not open a pull request: {why}"
                    )));
                }
            }
        }
        403 | 404 => {
            return Err(ApiError::bad(format!(
                "GitHub would not let you open a pull request in {}/{}",
                link.owner, link.name
            )))
        }
        _ => return Err(ApiError::upstream("GitHub could not open the pull request")),
    };
    let url = url.ok_or_else(|| ApiError::upstream("GitHub sent an unexpected answer"))?;
    Ok(Json(
        json!({"url": url, "branch": head, "existing": existing, "left": left}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_are_named_or_pasted() {
        let pair = |o: &str, n: &str| Some((o.to_owned(), n.to_owned()));
        assert_eq!(repository_name("jen/gaudi"), pair("jen", "gaudi"));
        assert_eq!(
            repository_name(" https://github.com/example-lab/site.git "),
            pair("example-lab", "site")
        );
        assert_eq!(
            repository_name("github.com/jen/gaudi/"),
            pair("jen", "gaudi")
        );
        for bad in ["gaudi", "jen/gaudi/tree/main", "jen/..", "a b/c", ""] {
            assert_eq!(repository_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn branch_names_cannot_be_options_or_ranges() {
        for good in ["main", "release/2.1", "jen_fix-3"] {
            assert!(valid_branch(good), "{good}");
        }
        for bad in [
            "", "-f", "/x", "a..b", "a b", "x.lock", "a:b", "+main", "a@{1}", "x/", ".hidden",
            "a//b",
        ] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }

    #[test]
    fn a_refused_push_says_what_to_do_next() {
        let link = Link {
            repo_id: 1,
            owner: "jen".into(),
            name: "gaudi".into(),
            branch: "main".into(),
            url: "https://github.com/jen/gaudi".into(),
            private: true,
            public_ok: false,
        };
        let to_main = |said: &str| push_refusal(said, &link, "main");
        let protected =
            to_main("remote: error: GH006: Protected branch update failed for refs/heads/main.");
        assert_eq!(protected.code(), Some(error::code::GITHUB_PROTECTED));
        let ruled = "remote: error: GH013: Repository rule violations found for refs/heads/main.\nremote: Review all repository rules at https://github.com/jen/gaudi/rules\nremote: \nremote: - Changes must be made through a pull request.\nremote: \n ! [remote rejected] main -> main (push declined due to repository rule violations)";
        assert_eq!(to_main(ruled).code(), Some(error::code::GITHUB_PROTECTED));
        // Another rule is named, and no pull request is offered where it would not help.
        let signed = ruled.replace(
            "Changes must be made through a pull request",
            "Commits must have verified signatures",
        );
        let signed = to_main(&signed);
        assert_eq!(signed.code(), None);
        assert!(
            signed
                .1
                .ends_with("main: Commits must have verified signatures"),
            "{}",
            signed.1
        );
        let own = push_refusal(ruled, &link, "chat/x");
        assert_eq!(own.code(), None);
        // A secret is said to be one, with where it is, whatever else the message names.
        let secret = to_main("remote: error: GH013: Repository rule violations found for refs/heads/main.\nremote: \nremote: - GITHUB PUSH PROTECTION\nremote:   \u{2014}\u{2014}\u{2014}\nremote:     Resolve the following violations before pushing again\nremote: \nremote:     - Push cannot contain secrets\nremote: \nremote:       \u{2014}\u{2014} GitHub Personal Access Token \u{2014}\u{2014}\nremote:        locations:\nremote:          - commit: 8728dbe67aaa\nremote:            path: .github/workflows/ci.yml:4\nremote: \nremote:        (?) To push, remove secret from commit(s) or follow this URL to allow the secret.\nremote:        https://github.com/jen/gaudi/security/secret-scanning/unblock-secret/abc\n ! [remote rejected] main -> main (push declined due to repository rule violations)");
        assert_eq!(secret.code(), None);
        assert!(
            secret
                .1
                .contains("a secret in the code and refused the push (.github/workflows/ci.yml:4 in commit 8728dbe)"),
            "{}",
            secret.1
        );
        assert!(!secret.1.contains("unblock") && secret.1.len() <= 300);
        let behind = to_main(" ! [rejected] main -> main (fetch first)");
        assert_eq!(behind.code(), Some(error::code::GITHUB_BEHIND));
        let workflow = to_main(
            "refusing to allow a GitHub App to create or update workflow `.github/workflows/ci.yml` without `workflows` permission",
        );
        assert!(workflow.1.contains(".github/workflows"), "{}", workflow.1);
        let denied = to_main("remote: Permission to jen/gaudi.git denied to kim.\nfatal: unable to access: The requested URL returned error: 403");
        assert!(denied.1.contains("write access"), "{}", denied.1);
        assert_eq!(denied.code(), None);
    }

    #[test]
    fn tokens_never_show_in_what_git_said() {
        let remote = Remote::new("jen", "gaudi", "ghu_secret123456");
        let basic = remote.secrets[1].clone();
        let said = remote.clean(&format!("fatal: bad ghu_secret123456 and {basic}"));
        assert_eq!(said, "fatal: bad [token] and [token]");
        assert!(!remote.address.contains("ghu_"));
    }
}
