//! A project linked to a GitHub repository. The link names one branch; Push sends the
//! project's main there and Pull brings the branch's new commits in, combining the two
//! when both moved. Each person acts on GitHub as themselves, with the account they
//! connected (see `github`); the project's owner makes and removes the link.
//!
//! Chat never forces the linked branch. When GitHub has commits the project lacks,
//! Push asks for a Pull first; when the branch takes changes only through pull
//! requests, or the two sides changed the same lines, the project's code goes to a
//! branch of its own and a pull request is opened, to be settled on GitHub.

use super::github::{self, Account};
use super::history::visible;
use super::repo::{self, Repo, MAX_TRANSFER};
use super::{author, export};
use crate::{auth::Identity, error, error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// Where the linked branch is kept in the temporary repository after a fetch.
const TIP: &str = "refs/remotes/github/tip";
/// The most one fetch from GitHub may bring in.
const MAX_FETCH: usize = 3 * MAX_TRANSFER;
/// How many exchanges with GitHub run at once on this server: each rebuilds the
/// project's repository in the temporary folder.
static RUNNING: Semaphore = Semaphore::const_new(4);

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
    auto_push: bool,
}

pub(crate) async fn load(pool: &PgPool, project: Uuid) -> Result<Option<Link>, ApiError> {
    Ok(sqlx::query_as(
        "SELECT repo_id, owner, name, branch, auto_push FROM project_code_links WHERE project_id = $1",
    )
    .bind(project)
    .fetch_optional(pool)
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
        "SELECT l.owner, l.name, l.branch, l.url, l.private, l.auto_push, l.remote_tip, l.checked_main, l.ahead, l.behind,
                l.checked_at, l.pushed_at, l.pulled_at, l.push_error, pc.main, COALESCE(pc.commits, 0) AS commits,
                t.commits AS checked_commits, p.owner_id = $2 AS mine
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

/// Fetches the linked branch into `repo`. None when GitHub has no such branch yet,
/// as in a repository that is still empty.
async fn fetch_tip(repo: &Repo, remote: &Remote, link: &Link) -> Result<Option<String>, ApiError> {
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
    tracing::info!(repository = %format!("{}/{}", link.owner, link.name), said = %said.trim(), "could not fetch from GitHub");
    Err(if refused(&said) {
        ApiError::bad(format!(
            "GitHub would not let you read {}/{}. {}",
            link.owner, link.name, REACH_HINT
        ))
    } else {
        ApiError::upstream("Could not reach the repository on GitHub")
    })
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

async fn record(
    pool: &PgPool,
    project: Uuid,
    main: Option<&str>,
    seen: &Seen,
) -> Result<(), ApiError> {
    sqlx::query("UPDATE project_code_links SET remote_tip = $2, checked_main = $3, ahead = $4, behind = $5, checked_at = NOW() WHERE project_id = $1")
        .bind(project)
        .bind(&seen.tip)
        .bind(main)
        .bind(seen.ahead.min(i64::from(i32::MAX)) as i32)
        .bind(seen.behind.min(i64::from(i32::MAX)) as i32)
        .execute(pool)
        .await?;
    Ok(())
}

/// The linked repository as it is on GitHub now. A repository that was renamed or
/// moved is followed by its id, and the link takes its new name.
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
    if now.owner != link.owner || now.name != link.name {
        sqlx::query("UPDATE project_code_links SET owner = $2, name = $3, url = $4, private = $5 WHERE project_id = $1")
            .bind(project)
            .bind(&now.owner)
            .bind(&now.name)
            .bind(&now.url)
            .bind(now.private)
            .execute(pool)
            .await?;
        link.owner = now.owner;
        link.name = now.name;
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
    if find(account, &made.owner, &made.name).await?.is_none() {
        // The installation covers chosen repositories: add this one to them.
        let installation = github::installations(&account.api)
            .await?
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
/// repository gets the project's code at once. Answers what waits on each side.
async fn attach(
    s: &AppState,
    user: &Identity,
    id: Uuid,
    account: &Account,
    found: &Info,
    branch: Option<&str>,
    created: bool,
) -> Result<(Link, Seen), ApiError> {
    let pool = &s.store.pool;
    let mut link = Link {
        repo_id: found.id,
        owner: found.owner.clone(),
        name: found.name.clone(),
        branch: branch
            .map(str::trim)
            .unwrap_or(&found.default_branch)
            .to_owned(),
        auto_push: false,
    };
    let turn = RUNNING.acquire().await.map_err(|_| ApiError::internal())?;
    let repo = Repo::load(&mut *pool.acquire().await?, id).await?;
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
    sqlx::query("INSERT INTO project_code_links(project_id,repo_id,owner,name,branch,url,private,linked_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)
        ON CONFLICT (project_id) DO UPDATE SET repo_id=$2, owner=$3, name=$4, branch=$5, url=$6, private=$7, linked_by=$8, linked_at=NOW(),
            auto_push = project_code_links.auto_push AND project_code_links.repo_id = $2, push_error=NULL, pushed_at=NULL, pulled_at=NULL")
        .bind(id)
        .bind(found.id)
        .bind(&found.owner)
        .bind(&found.name)
        .bind(&link.branch)
        .bind(&found.url)
        .bind(found.private)
        .bind(user.id)
        .execute(pool)
        .await?;
    record(pool, id, repo.main.as_deref(), &seen).await?;
    drop(repo);
    drop(turn);
    if created && seen.ahead > 0 {
        push_now(s, user, id, &mut link, account).await?;
    }
    Ok((link, seen))
}

/// Links the project to a repository, new or existing.
async fn link(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<LinkInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let project_name = owned(pool, user.id, id).await?;
    let account = github::account(&s, user.id).await?;
    let (found, created) = resolve(&s, &account, &body, &project_name).await?;
    attach(
        &s,
        &user,
        id,
        &account,
        &found,
        body.branch.as_deref(),
        created,
    )
    .await?;
    Ok(Json(
        json!({"link": view(pool, id, user.id).await?, "created": created}),
    ))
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
    let pool = &s.store.pool;
    let account = github::account(&s, user.id).await?;
    let (found, created) = resolve(&s, &account, &body, "").await?;
    let branch = body.branch.as_deref().map(str::trim);
    // One of the person's own first, then one shared with them.
    let existing: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT p.id FROM project_code_links l JOIN projects p ON p.id = l.project_id
         WHERE l.repo_id = $2 AND ($3::text IS NULL OR l.branch = $3) AND {}
         ORDER BY p.owner_id = $1 DESC, l.linked_at LIMIT 1",
        crate::projects::VISIBLE
    ))
    .bind(user.id)
    .bind(found.id)
    .bind(branch)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = existing {
        let name = visible(pool, user.id, id).await?;
        return Ok(Json(json!({
            "project": {"id": id, "name": name},
            "link": view(pool, id, user.id).await?,
            "made": false, "created": false, "pulled": 0,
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
        let (link, seen) = attach(&s, &user, id, &account, &found, branch, created).await?;
        match seen.behind > 0 {
            true => pull_now(&s, &user, id, &link, &account).await,
            false => Ok(json!({"pulled": 0})),
        }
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
        "made": true, "created": created, "pulled": pulled["pulled"],
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChangeInput {
    auto_push: bool,
}

/// Turns pushing after every Sync on or off.
async fn change(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<ChangeInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    owned(pool, user.id, id).await?;
    let done = sqlx::query(
        "UPDATE project_code_links SET auto_push = $2, push_error = NULL WHERE project_id = $1",
    )
    .bind(id)
    .bind(body.auto_push)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({"link": view(pool, id, user.id).await?})))
}

/// Removes the link. The repository on GitHub and the project's code both stay as
/// they are.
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

/// Everything an exchange with GitHub starts with: a member of the project, their
/// GitHub account, and the link as it is on GitHub now.
async fn begin(
    s: &AppState,
    headers: &HeaderMap,
    project: Uuid,
) -> Result<(Identity, String, Link, Account), ApiError> {
    let user = s.auth.require(headers, true).await?;
    let pool = &s.store.pool;
    let name = visible(pool, user.id, project).await?;
    let mut link = load(pool, project)
        .await?
        .ok_or_else(|| ApiError::bad("This project is not linked to a repository yet"))?;
    let account = github::account(s, user.id).await?;
    current(pool, project, &mut link, &account).await?;
    Ok((user, name, link, account))
}

/// Looks at GitHub again: how many commits wait to be pushed and pulled.
async fn check(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, _, link, account) = begin(&s, &headers, id).await?;
    let pool = &s.store.pool;
    let _turn = RUNNING.acquire().await.map_err(|_| ApiError::internal())?;
    let repo = Repo::load(&mut *pool.acquire().await?, id).await?;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = fetch_tip(&repo, &remote, &link).await?;
    let seen = compare(&repo, tip).await?;
    record(pool, id, repo.main.as_deref(), &seen).await?;
    Ok(Json(
        json!({"link": view(pool, id, user.id).await?, "related": seen.related}),
    ))
}

/// What a refused push means, from what git said.
fn push_refusal(said: &str, link: &Link) -> ApiError {
    let lower = said.to_lowercase();
    let at = format!("{}/{}", link.owner, link.name);
    if lower.contains("workflow")
        && (lower.contains("refusing to allow") || lower.contains("permission"))
    {
        ApiError::bad(
            "GitHub refused the push because it changes files under .github/workflows, and this server's GitHub App may not change workflows",
        )
    } else if lower.contains("protected branch")
        || lower.contains("gh006")
        || lower.contains("gh013")
        || lower.contains("rule violations")
    {
        ApiError::conflict(format!(
            "GitHub takes changes to {} only through pull requests. Open a pull request instead",
            link.branch
        ))
        .with_code(error::code::GITHUB_PROTECTED)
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

/// Sends the project's main to the linked branch, when GitHub has nothing the
/// project lacks. Answers how many commits went.
async fn push_now(
    s: &AppState,
    user: &Identity,
    project: Uuid,
    link: &mut Link,
    account: &Account,
) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let _turn = RUNNING.acquire().await.map_err(|_| ApiError::internal())?;
    let repo = Repo::load(&mut *pool.acquire().await?, project).await?;
    let Some(main) = repo.main.clone() else {
        return Err(ApiError::bad(
            "There is no code to push yet. Sync from a chat first",
        ));
    };
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = fetch_tip(&repo, &remote, link).await?;
    let seen = compare(&repo, tip).await?;
    if !seen.related {
        return Err(other_history());
    }
    record(pool, project, Some(&main), &seen).await?;
    if seen.behind > 0 {
        return Err(ApiError::conflict(format!(
            "GitHub has {} this project does not have. Pull {} first",
            plural(seen.behind, "commit"),
            if seen.behind == 1 { "it" } else { "them" }
        ))
        .with_code(error::code::GITHUB_BEHIND));
    }
    if seen.ahead > 0 {
        let refspec = format!("refs/heads/main:refs/heads/{}", link.branch);
        let out = remote
            .git(&repo, &["push", "--quiet", &remote.address, &refspec], None)
            .await?;
        if !out.ok {
            let said = remote.clean(&out.stderr);
            tracing::info!(repository = %format!("{}/{}", link.owner, link.name), said = %said.trim(), "push to GitHub failed");
            return Err(push_refusal(&said, link));
        }
    }
    sqlx::query("UPDATE project_code_links SET remote_tip = $2, checked_main = $2, ahead = 0, behind = 0, checked_at = NOW(), pushed_at = NOW(), pushed_by = $3, push_error = NULL WHERE project_id = $1")
        .bind(project)
        .bind(&main)
        .bind(user.id)
        .execute(pool)
        .await?;
    Ok(json!({"pushed": seen.ahead, "sha": main}))
}

fn plural(n: i64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

async fn push(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, _, mut link, account) = begin(&s, &headers, id).await?;
    let mut out = push_now(&s, &user, id, &mut link, &account).await?;
    out["link"] = json!(view(&s.store.pool, id, user.id).await?);
    Ok(Json(out))
}

/// After a Sync moved the project's main: pushes it to the linked repository when
/// the link says so and the person who synced has connected GitHub. It runs on its
/// own; why it did not go through is kept on the link until a push does.
pub fn after_sync(s: &AppState, user: &Identity, project: Uuid) {
    let (s, user) = (s.clone(), user.clone());
    tokio::spawn(async move {
        let pool = &s.store.pool;
        let Ok(Some(mut link)) = load(pool, project).await else {
            return;
        };
        if !link.auto_push {
            return;
        }
        let pushed = async {
            let account = github::account(&s, user.id).await?;
            current(pool, project, &mut link, &account).await?;
            push_now(&s, &user, project, &mut link, &account).await
        }
        .await;
        if let Err(error) = pushed {
            let why: String = error.1.chars().take(300).collect();
            let _ =
                sqlx::query("UPDATE project_code_links SET push_error = $2 WHERE project_id = $1")
                    .bind(project)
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
    let (user, _, link, account) = begin(&s, &headers, id).await?;
    Ok(Json(pull_now(&s, &user, id, &link, &account).await?))
}

async fn pull_now(
    s: &AppState,
    user: &Identity,
    id: Uuid,
    link: &Link,
    account: &Account,
) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let turn = RUNNING.acquire().await.map_err(|_| ApiError::internal())?;
    let repo = Repo::load(&mut *pool.acquire().await?, id).await?;
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let tip = fetch_tip(&repo, &remote, link).await?;
    let seen = compare(&repo, tip.clone()).await?;
    if !seen.related {
        return Err(other_history());
    }
    let old = repo.main.clone();
    let Some(tip) = tip.filter(|_| seen.behind > 0) else {
        record(pool, id, old.as_deref(), &seen).await?;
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
            record(pool, id, old.as_deref(), &seen).await?;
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
    drop(turn);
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
    record(pool, id, Some(&main), &after).await?;
    sqlx::query("UPDATE project_code_links SET pulled_at = NOW() WHERE project_id = $1")
        .bind(id)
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
/// the linked branch: for a branch that takes changes only that way, and for
/// changes to the same lines on both sides. The branch is Chat's to overwrite.
async fn pull_request(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (_, project_name, link, account) = begin(&s, &headers, id).await?;
    let pool = &s.store.pool;
    let turn = RUNNING.acquire().await.map_err(|_| ApiError::internal())?;
    let repo = Repo::load(&mut *pool.acquire().await?, id).await?;
    if repo.main.is_none() {
        return Err(ApiError::bad(
            "There is no code to push yet. Sync from a chat first",
        ));
    }
    let mut head = format!("chat/{}", export::slug(&project_name));
    if head == link.branch {
        head.push_str("-changes");
    }
    let remote = Remote::new(&link.owner, &link.name, account.api.token());
    let refspec = format!("+refs/heads/main:refs/heads/{head}");
    let out = remote
        .git(&repo, &["push", "--quiet", &remote.address, &refspec], None)
        .await?;
    if !out.ok {
        let said = remote.clean(&out.stderr);
        tracing::info!(said = %said.trim(), "push of a pull request's branch failed");
        return Err(push_refusal(&said, &link));
    }
    drop(repo);
    drop(turn);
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
        json!({"url": url, "branch": head, "existing": existing}),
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
            auto_push: false,
        };
        let protected = push_refusal(
            "remote: error: GH006: Protected branch update failed for refs/heads/main.",
            &link,
        );
        assert_eq!(protected.code(), Some(error::code::GITHUB_PROTECTED));
        let behind = push_refusal(" ! [rejected] main -> main (fetch first)", &link);
        assert_eq!(behind.code(), Some(error::code::GITHUB_BEHIND));
        let workflow = push_refusal(
            "refusing to allow a GitHub App to create or update workflow `.github/workflows/ci.yml` without `workflows` permission",
            &link,
        );
        assert!(workflow.1.contains(".github/workflows"), "{}", workflow.1);
        let denied = push_refusal("remote: Permission to jen/gaudi.git denied to kim.\nfatal: unable to access: The requested URL returned error: 403", &link);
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
