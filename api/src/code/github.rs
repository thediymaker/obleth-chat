//! GitHub, connected once. An administrator makes a GitHub App for this installation
//! (GitHub's manifest flow: one click here, one on GitHub), or enters one made by
//! hand. Each person then connects their own GitHub account to it: the authorization
//! code flow with PKCE, with a state bound to the sign-in that started it and used
//! once. Chat only ever acts on GitHub as the person who connected, and only on what
//! both they and the app were given.
//!
//! A person's tokens are sealed with the installation's secret key, bound to them. An
//! access token of the app lasts eight hours and is renewed with its refresh token,
//! once per person at a time (in memory on this replica, and with the row locked while
//! GitHub answers for the others). When GitHub refuses the refresh token, or an access
//! token that should still work, the person is asked to connect again.

use crate::audit::{self, Action, Target};
use crate::{
    auth::Identity, connections::Connections, error, error::ApiError, sandbox::Turns, AppState,
};
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use futures_util::{stream, StreamExt, TryStreamExt};
use openidconnect::PkceCodeChallenge;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::{LazyLock, OnceLock},
    time::Duration,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// How long a person has to come back from GitHub.
const TRIP_MINUTES: i32 = 10;
/// The most trips to GitHub one person may have under way.
const TRIPS_OPEN: i64 = 10;
/// An access token is renewed this many seconds before GitHub says it expires.
const EARLY: i64 = 120;
const TIMEOUT: Duration = Duration::from_secs(20);
/// The most Chat reads of one answer from GitHub.
const MAX_ANSWER: usize = 4 * 1024 * 1024;
/// Where a person lands after GitHub when nothing else is asked.
const SETTINGS: &str = "/settings/mcp";
/// Where an administrator sets GitHub up, and comes back to from making the app.
const ADMIN: &str = "/settings/admin/system";
/// The most installations and repositories listed for one person, and the most of the
/// repositories of one installation, which GitHub hands out a hundred at a time.
const MAX_INSTALLATIONS: usize = 10;
const MAX_LISTED: usize = 1000;
const MAX_PAGES: i64 = 10;
/// How many requests of one listing run at once.
const LISTING: usize = 4;

/// One change of a person's connection at a time. Those who wait hold no database
/// connection.
static ACCOUNTS: LazyLock<Turns> = LazyLock::new(Turns::default);
/// How many renewals run at once on this server: each holds a database connection
/// while GitHub answers.
static RENEWING: Semaphore = Semaphore::const_new(4);
/// How long a renewal waits for room among the others.
const RENEWAL_WAIT: Duration = Duration::from_secs(30);

/// Where GitHub is. Chat uses GitHub's own addresses; an installation in front of
/// GitHub Enterprise Server sets these, and tests point them at stand-ins.
pub(crate) fn api() -> String {
    crate::config::env::text("OBLETH_CHAT_GITHUB_API")
        .unwrap_or_else(|| "https://api.github.com".into())
        .trim_end_matches('/')
        .to_owned()
}
pub(crate) fn web() -> String {
    crate::config::env::text("OBLETH_CHAT_GITHUB_WEB")
        .unwrap_or_else(|| "https://github.com".into())
        .trim_end_matches('/')
        .to_owned()
}
pub(crate) fn git() -> String {
    crate::config::env::text("OBLETH_CHAT_GITHUB_GIT")
        .map(|v| v.trim_end_matches('/').to_owned())
        .unwrap_or_else(web)
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("obleth-chat")
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()
            .expect("a plain HTTP client")
    })
}

/// For requests that carry the app's secret or a code: these are never sent on to
/// wherever an answer points.
fn direct() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("obleth-chat")
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("a plain HTTP client")
    })
}

/// A page on GitHub named in one of its answers. Only an address on GitHub itself is
/// handed to a browser as a link.
pub(crate) fn page(value: &Value) -> Option<String> {
    let web = web();
    value
        .as_str()
        .filter(|u| {
            u.len() <= 500
                && !u.chars().any(|c| c.is_control() || c.is_whitespace())
                && u.strip_prefix(&web)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .map(str::to_owned)
}

fn unreachable() -> ApiError {
    ApiError::upstream("Could not reach GitHub")
}

fn not_set_up() -> ApiError {
    ApiError::feature_off("Connecting GitHub is not set up on this server")
}

/// The answer to connect, or connect again, with the code the interface acts on.
pub(crate) fn connect_first(message: &str) -> ApiError {
    ApiError::conflict(message).with_code(error::code::GITHUB_CONNECT)
}

async fn answer(response: reqwest::Response) -> Result<(u16, Value), ApiError> {
    let status = response.status().as_u16();
    let mut body = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await.map_err(|_| unreachable())? {
        if body.len() + chunk.len() > MAX_ANSWER {
            return Err(ApiError::upstream("GitHub sent more than Chat reads"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// GitHub's API as one person.
#[derive(Clone)]
pub(crate) struct Api {
    token: String,
    /// Whose connection this is, once it is saved.
    of: Option<(AppState, Uuid)>,
}

impl Api {
    /// With a token that is not saved as anyone's connection.
    fn new(token: &str) -> Self {
        Self {
            token: token.to_owned(),
            of: None,
        }
    }

    fn of(s: &AppState, user: Uuid, token: &str) -> Self {
        Self {
            token: token.to_owned(),
            of: Some((s.clone(), user)),
        }
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// One request: its status and JSON answer. `path` starts with a slash. An answer
    /// that refuses the token ends the person's connection, which holds it.
    pub(crate) async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ApiError> {
        let mut request = client()
            .request(method, format!("{}{path}", api()))
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(body);
        }
        let said = answer(request.send().await.map_err(|_| unreachable())?).await?;
        if said.0 == 401 {
            if let Some((s, user)) = &self.of {
                refused(s, *user, &self.token).await;
            }
        }
        Ok(said)
    }

    pub(crate) async fn get(&self, path: &str) -> Result<(u16, Value), ApiError> {
        self.send(reqwest::Method::GET, path, None).await
    }
}

/// The GitHub App an administrator set up for this installation.
#[derive(Clone)]
pub(crate) struct App {
    pub slug: String,
    pub name: String,
    pub client_id: String,
    secret: String,
    pub creates_repositories: bool,
}

pub(crate) const APP_AAD: &[u8] = b"github-app";

pub(crate) fn account_aad(user: Uuid) -> Vec<u8> {
    [b"github-account:".as_slice(), user.as_bytes().as_slice()].concat()
}

fn connections(s: &AppState) -> Result<Connections, ApiError> {
    s.connections.clone().ok_or_else(|| {
        ApiError::feature_off("Connecting GitHub needs connections to be on for this server")
    })
}

pub(crate) async fn app(s: &AppState) -> Result<Option<App>, ApiError> {
    let Some(connections) = &s.connections else {
        return Ok(None);
    };
    let row: Option<(String, String, String, Vec<u8>, bool)> = sqlx::query_as(
        "SELECT slug, name, client_id, client_secret, creates_repositories FROM github_app",
    )
    .fetch_optional(&s.store.pool)
    .await?;
    Ok(row.and_then(|(slug, name, client_id, sealed, creates)| {
        let secret = connections.open_value(APP_AAD, &sealed).or_else(|| {
            tracing::warn!("the GitHub App's client secret could not be decrypted");
            None
        })?;
        Some(App {
            slug,
            name,
            client_id,
            secret,
            creates_repositories: creates,
        })
    }))
}

/// GitHub refused a person's access token before its time: they took the app's access
/// back there. Their connection ends, unless it holds another token by now.
async fn refused(s: &AppState, user: Uuid, token: &str) {
    let Some((sealed, tokens)) = held(s, user).await else {
        return;
    };
    if tokens.access != token {
        return;
    }
    let _ = sqlx::query(
        "UPDATE github_accounts SET status = 'reconnect', updated_at = NOW() WHERE owner_id = $1 AND tokens = $2",
    )
    .bind(user)
    .bind(sealed)
    .execute(&s.store.pool)
    .await;
}

/// A person's tokens, as sealed. Times are Unix seconds.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    access: String,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    refresh: Option<String>,
    #[serde(default)]
    refresh_expires_at: Option<i64>,
}

impl Tokens {
    /// From GitHub's answer to a code or a refresh token.
    fn granted(answer: &Value) -> Option<Self> {
        let now = chrono::Utc::now().timestamp();
        let within = |key: &str| {
            answer[key]
                .as_i64()
                .filter(|n| *n > 0)
                .map(|n| now + n.min(400 * 86_400))
        };
        Some(Self {
            access: answer["access_token"]
                .as_str()
                .filter(|t| !t.is_empty() && t.len() <= 1024)?
                .to_owned(),
            expires_at: within("expires_in"),
            refresh: answer["refresh_token"]
                .as_str()
                .filter(|t| !t.is_empty() && t.len() <= 1024)
                .map(str::to_owned),
            refresh_expires_at: within("refresh_token_expires_in"),
        })
    }

    fn fresh(&self) -> bool {
        self.expires_at
            .is_none_or(|at| at - EARLY > chrono::Utc::now().timestamp())
    }
}

/// A connected person, ready to act on GitHub.
pub(crate) struct Account {
    pub login: String,
    pub api: Api,
}

/// A request to GitHub's token endpoint as the app.
async fn token_request(app: &App, form: &[(&str, &str)]) -> Result<(u16, Value), ApiError> {
    let mut all = vec![
        ("client_id", app.client_id.as_str()),
        ("client_secret", app.secret.as_str()),
    ];
    all.extend_from_slice(form);
    let response = direct()
        .post(format!("{}/login/oauth/access_token", web()))
        .header("accept", "application/json")
        .form(&all)
        .send()
        .await
        .map_err(|_| unreachable())?;
    answer(response).await
}

/// The answer when a person's connection has ended.
fn again() -> ApiError {
    connect_first("Your GitHub connection has ended. Connect GitHub again")
}

type AccountRow = (String, Vec<u8>, String);
const ACCOUNT: &str = "SELECT login, tokens, status FROM github_accounts WHERE owner_id = $1";

/// A person's login and tokens from their row, when their connection stands.
fn read_account(
    connections: &Connections,
    user: Uuid,
    row: Option<AccountRow>,
) -> Result<(String, Tokens), ApiError> {
    let Some((login, sealed, status)) = row else {
        return Err(connect_first("Connect your GitHub account first"));
    };
    let tokens = connections
        .open_value(&account_aad(user), &sealed)
        .and_then(|t| serde_json::from_str::<Tokens>(&t).ok())
        .filter(|t| !t.access.is_empty());
    match (tokens, status.as_str()) {
        (Some(tokens), "connected") => Ok((login, tokens)),
        _ => Err(again()),
    }
}

/// The person's GitHub account with a token that works now, renewed when it has
/// expired. Answers `github_connect` when they have none or have to connect again.
pub(crate) async fn account(s: &AppState, user: Uuid) -> Result<Account, ApiError> {
    // Most of the time the token works as it is, and nothing waits.
    if let Some(account) = working(s, user).await? {
        return Ok(account);
    }
    // GitHub takes a refresh token once, so the renewal and its save run to their end
    // even when the person's request is gone.
    let s = s.clone();
    tokio::spawn(async move {
        let _turn = ACCOUNTS.take(&user.to_string()).await;
        renewed(&s, user).await
    })
    .await
    .map_err(|_| ApiError::internal())?
}

/// The person's account when its token still works.
async fn working(s: &AppState, user: Uuid) -> Result<Option<Account>, ApiError> {
    let connections = connections(s)?;
    let row: Option<AccountRow> = sqlx::query_as(ACCOUNT)
        .bind(user)
        .fetch_optional(&s.store.pool)
        .await?;
    let (login, tokens) = read_account(&connections, user, row)?;
    Ok(tokens.fresh().then(|| Account {
        login,
        api: Api::of(s, user, &tokens.access),
    }))
}

/// As `account`, for a caller that has the person's turn.
async fn renewed(s: &AppState, user: Uuid) -> Result<Account, ApiError> {
    if let Some(account) = working(s, user).await? {
        return Ok(account);
    }
    let connections = connections(s)?;
    let app = app(s).await?;
    let _room = tokio::time::timeout(RENEWAL_WAIT, RENEWING.acquire())
        .await
        .map_err(|_| ApiError::unavailable("GitHub is slow to answer. Try again shortly"))?
        .map_err(|_| ApiError::internal())?;
    // To renew, the row is locked and read again: another replica may have renewed it
    // meanwhile, and a refresh token works once.
    let mut tx = s.store.pool.begin().await?;
    let row: Option<AccountRow> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{ACCOUNT} FOR UPDATE")))
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?;
    let sealed = row.as_ref().map(|(_, sealed, _)| sealed.clone());
    let (login, tokens) = read_account(&connections, user, row)?;
    if tokens.fresh() {
        return Ok(Account {
            login,
            api: Api::of(s, user, &tokens.access),
        });
    }
    let ended = |tx: sqlx::Transaction<'static, sqlx::Postgres>| async move {
        let mut tx = tx;
        let _ = sqlx::query(
            "UPDATE github_accounts SET status = 'reconnect', updated_at = NOW() WHERE owner_id = $1",
        )
        .bind(user)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
    };
    let (Some(refresh), Some(app)) = (tokens.refresh.clone(), app) else {
        ended(tx).await;
        return Err(again());
    };
    let (status, said) = token_request(
        &app,
        &[("grant_type", "refresh_token"), ("refresh_token", &refresh)],
    )
    .await?;
    let Some(new) = Tokens::granted(&said) else {
        let error = said["error"].as_str().unwrap_or("");
        tracing::info!(status, error, "GitHub did not renew a person's token");
        if matches!(error, "bad_refresh_token" | "unauthorized_client") {
            ended(tx).await;
            return Err(again());
        }
        if error == "incorrect_client_credentials" {
            tracing::error!(
                "GitHub refused this installation's GitHub App; check its client secret"
            );
        }
        return Err(ApiError::upstream(
            "GitHub could not renew your connection just now. Try again shortly",
        ));
    };
    let saved = serde_json::to_string(&new).map_err(|_| ApiError::internal())?;
    let saved = connections.seal_value(&account_aad(user), &saved);
    const SAVE: &str = "UPDATE github_accounts SET tokens = $2, updated_at = NOW() WHERE owner_id = $1 AND tokens = $3";
    let first = async {
        sqlx::query(SAVE)
            .bind(user)
            .bind(&saved)
            .bind(&sealed)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    if let Err(mut error) = first.await {
        // The old refresh token is spent, so the new one is worth a few more tries.
        let mut kept = false;
        let mut sealed = sealed;
        for pause in [200, 1000, 3000] {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            let again = sqlx::query(SAVE)
                .bind(user)
                .bind(&saved)
                .bind(&sealed)
                .execute(&s.store.pool)
                .await;
            match again {
                // The spent tokens may have been sealed again with another key
                // meanwhile; anything else there now is newer than these.
                Ok(done) if done.rows_affected() == 0 => match held(s, user).await {
                    Some((now, there)) if there.refresh.as_ref() == Some(&refresh) => {
                        sealed = Some(now);
                    }
                    _ => {
                        kept = true;
                        break;
                    }
                },
                Ok(_) => {
                    kept = true;
                    break;
                }
                Err(e) => error = e,
            }
        }
        if !kept {
            tracing::error!(%error, "a renewed GitHub token could not be saved");
            return Err(error.into());
        }
    }
    Ok(Account {
        login,
        api: Api::of(s, user, &new.access),
    })
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/github", get(overview))
        .route("/api/github/app", put(save_app).delete(remove_app))
        .route("/api/github/app/manifest", post(manifest))
        .route("/api/github/app/start", get(start))
        .route("/api/github/app/created", get(created))
        .route("/api/github/connect", post(connect))
        .route("/api/github/callback", get(callback))
        .route("/api/github/account", delete(disconnect))
        .route("/api/github/repositories", get(repositories))
}

fn origin(s: &AppState) -> &str {
    s.auth.origin().trim_end_matches('/')
}
fn callback_uri(s: &AppState) -> String {
    format!("{}/api/github/callback", origin(s))
}
async fn view(s: &AppState, user: &Identity) -> Result<Value, ApiError> {
    let app = app(s).await?;
    type Row = (
        String,
        Option<String>,
        String,
        chrono::DateTime<chrono::Utc>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT login, name, status, connected_at FROM github_accounts WHERE owner_id = $1",
    )
    .bind(user.id)
    .fetch_optional(&s.store.pool)
    .await?;
    let web = web();
    let mut out = json!({
        "available": s.connections.is_some(),
        "app": app.as_ref().map(|a| json!({
            "name": a.name,
            "slug": a.slug,
            "url": format!("{web}/apps/{}", a.slug),
            "installUrl": format!("{web}/apps/{}/installations/new", a.slug),
            "createsRepositories": a.creates_repositories,
        })),
        "account": row.map(|(login, name, status, at)| json!({
            "login": login, "name": name, "status": status, "connectedAt": at,
            "url": format!("{web}/{login}"),
        })),
    });
    if user.is_admin() {
        out["setup"] = json!({
            "homepage": origin(s),
            "callbackUrl": callback_uri(s),
            "setupUrl": format!("{}{SETTINGS}?github=installed", origin(s)),
        });
    }
    Ok(out)
}

/// GitHub as the person sees it: whether this server has its app, and whether they
/// are connected and as whom. An administrator also sees the addresses the app uses.
async fn overview(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    Ok(Json(view(&s, &user).await?))
}

fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// A path on this site to come back to, or Settings.
fn back_to(next: Option<&str>) -> String {
    match next {
        Some(next)
            if next.starts_with('/')
                && !next.starts_with("//")
                && !next.contains(['\\', '#'])
                && next.len() <= 512
                && !next.chars().any(char::is_control)
                && !next.starts_with("/api/") =>
        {
            next.to_owned()
        }
        _ => SETTINGS.to_owned(),
    }
}

/// Starts a trip to GitHub for this sign-in and answers the state to carry.
async fn start_trip(
    s: &AppState,
    user: &Identity,
    purpose: &str,
    verifier: Option<&str>,
    options: Value,
    next: Option<&str>,
) -> Result<String, ApiError> {
    let session = user.session.ok_or_else(ApiError::unauthorized)?;
    let pool = &s.store.pool;
    sqlx::query("DELETE FROM github_trips WHERE owner_id = $1 AND expires_at <= NOW()")
        .bind(user.id)
        .execute(pool)
        .await?;
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM github_trips WHERE owner_id = $1")
        .bind(user.id)
        .fetch_one(pool)
        .await?;
    if open >= TRIPS_OPEN {
        return Err(ApiError::too_many(
            "Too many trips to GitHub at once. Wait a few minutes and try again.",
        ));
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let state = URL_SAFE_NO_PAD.encode(bytes);
    sqlx::query("INSERT INTO github_trips(state_hash,owner_id,session_id,purpose,pkce_verifier,options,return_to,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,NOW() + make_interval(mins => $8))")
        .bind(digest(&state))
        .bind(user.id)
        .bind(session)
        .bind(purpose)
        .bind(verifier)
        .bind(options)
        .bind(back_to(next))
        .bind(TRIP_MINUTES)
        .execute(pool)
        .await?;
    Ok(state)
}

#[derive(sqlx::FromRow)]
struct Trip {
    pkce_verifier: Option<String>,
    return_to: Option<String>,
}

/// Takes the trip a state belongs to, which uses the state up: only the sign-in that
/// started it, as the same person, comes back from GitHub with it, once.
async fn take_trip(
    s: &AppState,
    headers: &HeaderMap,
    purpose: &str,
    state: Option<String>,
    admin: bool,
) -> Option<(Identity, Trip)> {
    let user = match admin {
        true => s.auth.require_admin(headers, false).await.ok()?,
        false => s.auth.require(headers, false).await.ok()?,
    };
    let session = user.session?;
    let state = state.filter(|st| !st.is_empty() && st.len() <= 1024)?;
    let trip: Option<Trip> = sqlx::query_as("DELETE FROM github_trips WHERE state_hash = $1 AND owner_id = $2 AND session_id = $3 AND purpose = $4 AND expires_at > NOW() RETURNING pkce_verifier, return_to")
        .bind(digest(&state))
        .bind(user.id)
        .bind(session)
        .bind(purpose)
        .fetch_optional(&s.store.pool)
        .await
        .ok()
        .flatten();
    if trip.is_none() {
        tracing::info!("someone came back from GitHub with a state this sign-in did not start");
    }
    Some((user, trip?))
}

fn back(to: &str, outcome: &str) -> Response {
    let separator = if to.contains('?') { '&' } else { '?' };
    let mut response = Redirect::to(&format!("{to}{separator}github={outcome}")).into_response();
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManifestInput {
    /// The organization that will own the app; a personal account when missing.
    organization: Option<String>,
    /// Ask for the permission that lets Chat create repositories.
    #[serde(default)]
    create_repositories: bool,
}

pub(crate) fn valid_login(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 39
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// What Chat asks GitHub to make: an app that reads and writes the code of the
/// repositories people give it, opens pull requests, and may change workflow files
/// (GitHub refuses a push that touches them otherwise). It gets no webhook.
fn manifest_for(origin: &str, site: &str, create_repositories: bool) -> Value {
    let mut permissions = json!({
        "contents": "write",
        "metadata": "read",
        "pull_requests": "write",
        "workflows": "write",
    });
    if create_repositories {
        permissions["administration"] = json!("write");
    }
    // GitHub takes names of up to 34 characters; the administrator can change it there.
    let name: String = format!("{site} code").chars().take(34).collect();
    json!({
        "name": name,
        "url": origin,
        "description": format!("Lets people on {site} link a project to a repository, push to it and pull from it."),
        "hook_attributes": {"url": format!("{origin}/api/github/hook"), "active": false},
        "redirect_url": format!("{origin}/api/github/app/created"),
        "callback_urls": [format!("{origin}/api/github/callback")],
        "setup_url": format!("{origin}{SETTINGS}?github=installed"),
        "setup_on_update": true,
        "request_oauth_on_install": false,
        "public": true,
        "default_events": [],
        "default_permissions": permissions,
    })
}

/// What this installation is called: the name an administrator gave it, or its host.
async fn site_name(s: &AppState) -> String {
    let named: Option<String> = sqlx::query_scalar("SELECT site_name FROM appearance WHERE id")
        .fetch_optional(&s.store.pool)
        .await
        .ok()
        .flatten()
        .flatten();
    named
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            let host = url::Url::parse(origin(s))
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| "this server".into());
            format!("Chat at {host}")
        })
}

/// Starts making the installation's GitHub App: answers the address of the page
/// that takes the administrator to GitHub, which shows the app it is about to create
/// and, once they agree, sends them back with a code.
async fn manifest(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ManifestInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require_admin(&headers, true).await?;
    connections(&s)?;
    let organization = body
        .organization
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty());
    if organization.is_some_and(|o| !valid_login(o)) {
        return Err(ApiError::bad("That is not a GitHub organization's name"));
    }
    let site = site_name(&s).await;
    let state = start_trip(
        &s,
        &user,
        "app",
        None,
        json!({"createRepositories": body.create_repositories, "organization": organization, "site": site}),
        Some(ADMIN),
    )
    .await?;
    Ok(Json(
        json!({"url": format!("/api/github/app/start?state={state}")}),
    ))
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The page that takes the administrator to GitHub. GitHub accepts the app's
/// description only as a form posted from the browser, and Chat's pages may post
/// forms to Chat alone; this one page may post to GitHub, and holds nothing else.
async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Back>,
) -> Response {
    let found = async {
        let user = s.auth.require_admin(&headers, false).await.ok()?;
        let state = input.state.filter(|st| !st.is_empty() && st.len() <= 1024)?;
        let options: Value = sqlx::query_scalar("SELECT options FROM github_trips WHERE state_hash = $1 AND owner_id = $2 AND session_id = $3 AND purpose = 'app' AND expires_at > NOW()")
            .bind(digest(&state))
            .bind(user.id)
            .bind(user.session?)
            .fetch_optional(&s.store.pool)
            .await
            .ok()
            .flatten()?;
        Some((state, options))
    }
    .await;
    let Some((state, options)) = found else {
        return back(ADMIN, "expired");
    };
    let web = web();
    let Some(to) = url::Url::parse(&web)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .filter(|o| o.starts_with("http"))
    else {
        return back(ADMIN, "failed");
    };
    let action = match options["organization"].as_str().filter(|o| valid_login(o)) {
        Some(org) => format!("{web}/organizations/{org}/settings/apps/new?state={state}"),
        None => format!("{web}/settings/apps/new?state={state}"),
    };
    let site = match options["site"].as_str() {
        Some(site) => site.to_owned(),
        None => site_name(&s).await,
    };
    let manifest = manifest_for(
        origin(&s),
        &site,
        options["createRepositories"].as_bool().unwrap_or(false),
    );
    let mut nonce = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let nonce = STANDARD.encode(nonce);
    let page = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Continue to GitHub</title>
<style>
body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: #0b0b0c; color: #e8e8ea; font: 15px/1.5 system-ui, sans-serif; }}
form {{ max-width: 28rem; padding: 1.5rem; }}
p {{ color: #a0a0a8; }}
button {{ font: inherit; padding: .5rem .9rem; border-radius: .5rem; border: 0; background: #e8e8ea; color: #0b0b0c; cursor: pointer; }}
</style>
</head>
<body>
<form method="post" action="{action}">
<input type="hidden" name="manifest" value="{manifest}">
<h1>Continue to GitHub</h1>
<p>GitHub will show the app it is about to create for {site}. Press Create there and you come back with it set up.</p>
<button type="submit">Continue to GitHub</button>
</form>
<script nonce="{nonce}">document.forms[0].submit()</script>
</body>
</html>
"#,
        action = escaped(&action),
        manifest = escaped(&manifest.to_string()),
        site = escaped(&site),
    );
    let policy = format!("default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-{nonce}'; form-action {to}; base-uri 'none'; frame-ancestors 'none'");
    let mut response = axum::response::Html(page).into_response();
    let h = response.headers_mut();
    if let Ok(policy) = HeaderValue::from_str(&policy) {
        h.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

#[derive(Deserialize)]
struct Back {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Saves the installation's app. A different app ends everyone's connections made
/// through the one before: their tokens belong to it.
#[allow(clippy::too_many_arguments)]
async fn store_app(
    s: &AppState,
    actor: Uuid,
    app_id: Option<i64>,
    slug: &str,
    name: &str,
    client_id: &str,
    secret: &str,
    owner: Option<&str>,
    creates: bool,
) -> Result<(), ApiError> {
    let connections = connections(s)?;
    let old = app(s).await?;
    let mut tx = s.store.pool.begin().await?;
    let before: Option<String> = sqlx::query_scalar("SELECT client_id FROM github_app FOR UPDATE")
        .fetch_optional(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO github_app(id,app_id,slug,name,client_id,client_secret,owner_login,creates_repositories,created_by) VALUES(TRUE,$1,$2,$3,$4,$5,$6,$7,$8)
        ON CONFLICT (id) DO UPDATE SET app_id=$1, slug=$2, name=$3, client_id=$4, client_secret=$5, owner_login=$6, creates_repositories=$7, created_by=$8, created_at=NOW()")
        .bind(app_id)
        .bind(slug)
        .bind(name)
        .bind(client_id)
        .bind(connections.seal_value(APP_AAD, secret))
        .bind(owner)
        .bind(creates)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    if before.is_some_and(|b| b != client_id) {
        end_everyone(s, &mut tx, old.as_ref()).await?;
    }
    audit::record(
        &mut *tx,
        Some(actor),
        Action::GITHUB_APP_SET,
        Target::site(),
        json!({"name": name, "slug": slug}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Ends every connection made through the app, which is going away or changing: the
/// tokens Chat holds are dropped at once, and each person's authorization of the app
/// is taken back at GitHub in the background. People keep their place, marked to
/// connect again.
async fn end_everyone(
    s: &AppState,
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    old: Option<&App>,
) -> Result<(), ApiError> {
    let rows: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT owner_id, tokens FROM github_accounts FOR UPDATE")
            .fetch_all(&mut **tx)
            .await?;
    sqlx::query(
        "UPDATE github_accounts SET status = 'reconnect', tokens = ''::bytea, updated_at = NOW()",
    )
    .execute(&mut **tx)
    .await?;
    let (Some(app), Some(connections)) = (old.cloned(), s.connections.clone()) else {
        return Ok(());
    };
    let held: Vec<Tokens> = rows
        .iter()
        .filter_map(|(user, sealed)| {
            serde_json::from_str(&connections.open_value(&account_aad(*user), sealed)?).ok()
        })
        .filter(|tokens: &Tokens| !tokens.access.is_empty())
        .collect();
    if !held.is_empty() {
        tokio::spawn(async move {
            let (all, mut left) = (held.len(), 0);
            for tokens in held {
                if !take_back(&app, tokens).await {
                    left += 1;
                }
            }
            if left > 0 {
                tracing::warn!(left, all, "GitHub kept some people's authorizations of the app that was replaced or removed; deleting the app at GitHub ends them");
            }
        });
    }
    Ok(())
}

/// Takes a person's authorization back with the tokens Chat held for them, renewed
/// first when they had expired.
async fn take_back(app: &App, tokens: Tokens) -> bool {
    if tokens.fresh() {
        return revoke(app, &tokens.access, true, true).await;
    }
    let renewed = match &tokens.refresh {
        Some(refresh) => token_request(
            app,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh)],
        )
        .await
        .ok()
        .and_then(|(_, said)| Tokens::granted(&said)),
        None => None,
    };
    match renewed {
        Some(new) => revoke(app, &new.access, true, true).await,
        None => revoke(app, &tokens.access, true, false).await,
    }
}

fn short(value: &Value, max: usize) -> Option<String> {
    value
        .as_str()
        .map(|v| v.chars().filter(|c| !c.is_control()).take(max).collect())
        .filter(|v: &String| !v.is_empty())
}

/// The administrator is back from GitHub with the code of the app it made: Chat
/// trades it, once, for the app's client id and secret.
async fn created(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Back>,
) -> Response {
    let Some((user, trip)) = take_trip(&s, &headers, "app", input.state, true).await else {
        return back(ADMIN, "expired");
    };
    let to = back_to(trip.return_to.as_deref());
    let Some(code) = input.code.filter(|c| {
        c.len() <= 200 && !c.is_empty() && c.chars().all(|c| c.is_ascii_alphanumeric())
    }) else {
        return back(&to, "cancelled");
    };
    let made = direct()
        .post(format!("{}/app-manifests/{code}/conversions", api()))
        .header("accept", "application/vnd.github+json")
        .send()
        .await;
    let said = match made {
        Ok(response) => answer(response).await,
        Err(_) => Err(unreachable()),
    };
    let Ok((201 | 200, said)) = said else {
        tracing::warn!("GitHub did not hand over the app it made");
        return back(&to, "failed");
    };
    let slug = short(&said["slug"], 100);
    let client_id = short(&said["client_id"], 100);
    let secret = said["client_secret"].as_str().filter(|v| !v.is_empty());
    let (Some(slug), Some(client_id), Some(secret)) = (slug, client_id, secret) else {
        tracing::warn!("GitHub's answer about the new app was missing its client id or secret");
        return back(&to, "failed");
    };
    let name = short(&said["name"], 100).unwrap_or_else(|| slug.clone());
    let owner = short(&said["owner"]["login"], 100);
    let creates = said["permissions"]["administration"] == "write";
    match store_app(
        &s,
        user.id,
        said["id"].as_i64(),
        &slug,
        &name,
        &client_id,
        secret,
        owner.as_deref(),
        creates,
    )
    .await
    {
        Ok(()) => back(&to, "app"),
        Err(error) => {
            tracing::warn!("could not save the GitHub App: {}", error.1);
            back(&to, "failed")
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppInput {
    slug: String,
    client_id: String,
    client_secret: String,
}

/// Sets up a GitHub App an administrator registered by hand.
async fn save_app(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AppInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require_admin(&headers, true).await?;
    // The address of the app's page is accepted as well as its short name.
    let slug = body
        .slug
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_owned();
    if slug.is_empty()
        || slug.len() > 100
        || !slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(ApiError::bad(
            "Enter the app's short name, the last part of its github.com/apps/… address",
        ));
    }
    let client_id = body.client_id.trim();
    if client_id.is_empty()
        || client_id.len() > 100
        || !client_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ApiError::bad("Enter the app's client ID"));
    }
    let secret = body.client_secret.trim();
    if secret.is_empty()
        || secret.len() > 512
        || !secret.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(ApiError::bad(
            "The client secret is one line of printable characters",
        ));
    }
    // What GitHub says about the app, when it answers without a sign-in.
    let about = client()
        .get(format!("{}/apps/{slug}", api()))
        .header("accept", "application/vnd.github+json")
        .send()
        .await;
    let about = match about {
        Ok(response) => answer(response)
            .await
            .ok()
            .filter(|(status, _)| *status == 200),
        Err(_) => None,
    }
    .map(|(_, v)| v)
    .unwrap_or(Value::Null);
    let name = short(&about["name"], 100).unwrap_or_else(|| slug.clone());
    store_app(
        &s,
        user.id,
        about["id"].as_i64(),
        &slug,
        &name,
        client_id,
        secret,
        short(&about["owner"]["login"], 100).as_deref(),
        about["permissions"]["administration"] == "write",
    )
    .await?;
    Ok(Json(view(&s, &user).await?))
}

/// Takes the GitHub App off this server. Connections made through it end; projects
/// keep their links, for when GitHub is set up again.
async fn remove_app(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require_admin(&headers, true).await?;
    let old = app(&s).await?;
    let mut tx = s.store.pool.begin().await?;
    let gone: Option<String> = sqlx::query_scalar("DELETE FROM github_app RETURNING name")
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(name) = gone {
        end_everyone(&s, &mut tx, old.as_ref()).await?;
        sqlx::query("DELETE FROM github_trips")
            .execute(&mut *tx)
            .await?;
        audit::record(
            &mut *tx,
            Some(user.id),
            Action::GITHUB_APP_REMOVED,
            Target::site(),
            json!({"name": name}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(view(&s, &user).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConnectInput {
    /// Where to come back to: a page of this site.
    next: Option<String>,
}

/// Starts a person's trip to GitHub to connect their account. Answers the address
/// to open.
async fn connect(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ConnectInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let app = app(&s).await?.ok_or_else(not_set_up)?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let state = start_trip(
        &s,
        &user,
        "connect",
        Some(verifier.secret()),
        json!({}),
        body.next.as_deref(),
    )
    .await?;
    let mut url = url::Url::parse(&format!("{}/login/oauth/authorize", web()))
        .map_err(|_| ApiError::internal())?;
    url.query_pairs_mut()
        .append_pair("client_id", &app.client_id)
        .append_pair("redirect_uri", &callback_uri(&s))
        .append_pair("state", &state)
        .append_pair("code_challenge", challenge.as_str())
        .append_pair("code_challenge_method", "S256");
    Ok(Json(json!({"url": url.as_str()})))
}

/// Who a token belongs to on GitHub: their id, login and name.
async fn whoami(api: &Api) -> Result<Option<(i64, String, Option<String>)>, ApiError> {
    let (status, me) = api.get("/user").await?;
    if status == 401 || status == 403 {
        return Ok(None);
    }
    let (Some(id), Some(login)) = (me["id"].as_i64(), short(&me["login"], 100)) else {
        return Err(ApiError::upstream("GitHub sent an unexpected answer"));
    };
    Ok(Some((id, login, short(&me["name"], 200))))
}

async fn save_account(
    s: &AppState,
    user: Uuid,
    who: &(i64, String, Option<String>),
    tokens: &Tokens,
) -> Result<(), ApiError> {
    let connections = connections(s)?;
    let saved = serde_json::to_string(tokens).map_err(|_| ApiError::internal())?;
    let mut tx = s.store.pool.begin().await?;
    // Someone may connect again without disconnecting first, and as somebody else on
    // GitHub: that their Syncs go on to it was chosen for the account they had.
    sqlx::query(
        "DELETE FROM project_code_push_choices WHERE owner_id = $1
            AND NOT EXISTS (SELECT 1 FROM github_accounts WHERE owner_id = $1 AND github_id = $2)",
    )
    .bind(user)
    .bind(who.0)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO github_accounts(owner_id,kind,github_id,login,name,tokens) VALUES($1,'app',$2,$3,$4,$5)
        ON CONFLICT (owner_id) DO UPDATE SET kind='app', github_id=$2, login=$3, name=$4, tokens=$5, status='connected', connected_at=NOW(), updated_at=NOW()")
        .bind(user)
        .bind(who.0)
        .bind(&who.1)
        .bind(&who.2)
        .bind(connections.seal_value(&account_aad(user), &saved))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// The tokens a person holds now, with the sealed value they came from.
async fn held(s: &AppState, user: Uuid) -> Option<(Vec<u8>, Tokens)> {
    let connections = s.connections.as_ref()?;
    let (sealed,): (Vec<u8>,) =
        sqlx::query_as("SELECT tokens FROM github_accounts WHERE owner_id = $1")
            .bind(user)
            .fetch_optional(&s.store.pool)
            .await
            .ok()
            .flatten()?;
    let tokens: Tokens =
        serde_json::from_str(&connections.open_value(&account_aad(user), &sealed)?).ok()?;
    (!tokens.access.is_empty()).then_some((sealed, tokens))
}

/// Takes a token of the app back at GitHub: the one token, or with `grant` the
/// person's whole authorization of the app. Says whether it is gone. `works` says
/// whether the token still works: GitHub answers 404 or 422 for a token it does not
/// know, which means the job is done already for one that worked, and says nothing
/// about the authorization behind one that had expired.
async fn revoke(app: &App, access: &str, grant: bool, works: bool) -> bool {
    let what = if grant { "grant" } else { "token" };
    let basic = STANDARD.encode(format!("{}:{}", app.client_id, app.secret));
    let sent = direct()
        .delete(format!("{}/applications/{}/{what}", api(), app.client_id))
        .header("authorization", format!("Basic {basic}"))
        .header("accept", "application/vnd.github+json")
        .json(&json!({"access_token": access}))
        .send()
        .await;
    sent.is_ok_and(|r| match r.status().as_u16() {
        204 => true,
        404 | 422 => works,
        _ => false,
    })
}

/// The person is back from GitHub: the code is traded for their tokens, which are
/// sealed. Either way they go back to where they started, told how it went.
async fn callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<Back>,
) -> Response {
    let Some((user, trip)) = take_trip(&s, &headers, "connect", input.state, false).await else {
        return back(SETTINGS, "expired");
    };
    let to = back_to(trip.return_to.as_deref());
    if input.error.is_some() {
        return back(&to, "cancelled");
    }
    let (Some(code), Some(verifier)) = (
        input.code.filter(|c| !c.is_empty() && c.len() <= 1024),
        trip.pkce_verifier,
    ) else {
        return back(&to, "failed");
    };
    let Ok(Some(app)) = app(&s).await else {
        return back(&to, "failed");
    };
    let redirect = callback_uri(&s);
    let said = token_request(
        &app,
        &[
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )
    .await;
    let tokens = match &said {
        Ok((_, said)) => Tokens::granted(said),
        Err(_) => None,
    };
    let Some(tokens) = tokens else {
        if let Ok((status, said)) = &said {
            tracing::warn!(
                status,
                error = said["error"].as_str().unwrap_or(""),
                "GitHub did not trade a code for tokens"
            );
        }
        return back(&to, "failed");
    };
    let Ok(Some(who)) = whoami(&Api::new(&tokens.access)).await else {
        return back(&to, "failed");
    };
    // A renewal under way would answer with the tokens this trip replaces.
    let turn = ACCOUNTS.take(&user.id.to_string()).await;
    let before = held(&s, user.id).await.map(|(_, tokens)| tokens.access);
    let saved = save_account(&s, user.id, &who, &tokens).await;
    drop(turn);
    if let Err(error) = saved {
        tracing::warn!("could not save a GitHub connection: {}", error.1);
        let access = tokens.access.clone();
        tokio::spawn(async move { revoke(&app, &access, false, true).await });
        return back(&to, "failed");
    }
    // The token this trip replaced is of no more use.
    if let Some(old) = before.filter(|old| *old != tokens.access) {
        tokio::spawn(async move { revoke(&app, &old, false, true).await });
    }
    back(&to, "connected")
}

/// Disconnects the person's GitHub account: Chat's authorization is taken back at
/// GitHub and the tokens are deleted. An expired token is renewed first, since GitHub
/// takes an authorization back only for one that works. The tokens are deleted even
/// when GitHub cannot be reached; the answer says whether GitHub took it.
async fn disconnect(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    sqlx::query("DELETE FROM github_trips WHERE owner_id = $1 AND purpose = 'connect'")
        .bind(user.id)
        .execute(&s.store.pool)
        .await?;
    let _turn = ACCOUNTS.take(&user.id.to_string()).await;
    let revoked = match (held(&s, user.id).await, app(&s).await?) {
        (Some((_, tokens)), Some(app)) => take_back(&app, tokens).await,
        _ => true,
    };
    // With the account go the choices made for it: another one connected later does not
    // push after a Sync until its person says so.
    for forget in [
        "DELETE FROM project_code_push_choices WHERE owner_id = $1",
        "DELETE FROM github_accounts WHERE owner_id = $1",
    ] {
        sqlx::query(forget)
            .bind(user.id)
            .execute(&s.store.pool)
            .await?;
    }
    let mut answer = view(&s, &user).await?;
    answer["revoked"] = json!(revoked);
    Ok(Json(answer))
}

/// A repository as GitHub describes it, as the pickers show it.
pub(crate) fn repository_json(r: &Value) -> Option<Value> {
    let full = r["full_name"].as_str()?;
    let (owner, name) = full.split_once('/')?;
    Some(json!({
        "id": r["id"].as_i64()?,
        "fullName": full,
        "owner": owner,
        "name": name,
        "private": r["private"].as_bool().unwrap_or(true),
        "defaultBranch": r["default_branch"].as_str().unwrap_or("main"),
        "pushedAt": r["pushed_at"].as_str(),
        "canPush": r["permissions"]["push"].as_bool().unwrap_or(false),
        "url": page(&r["html_url"]),
        "description": short(&r["description"], 200),
    }))
}

/// Whether GitHub gave a list, or why it did not: an outage never reads as "nothing".
fn listed(status: u16) -> Result<(), ApiError> {
    match status {
        200 => Ok(()),
        401 => Err(again()),
        _ => Err(ApiError::upstream(
            "GitHub could not list your repositories just now. Try again shortly",
        )),
    }
}

/// The accounts the app was added to, as the person may see them.
pub(crate) async fn installations(api: &Api) -> Result<Vec<Value>, ApiError> {
    let (status, said) = api.get("/user/installations?per_page=100").await?;
    listed(status)?;
    Ok(said["installations"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|i| {
                    Some(json!({
                        "id": i["id"].as_i64()?,
                        "login": i["account"]["login"].as_str()?,
                        "organization": i["account"]["type"] == "Organization",
                        "all": i["repository_selection"] == "all",
                        "manageUrl": page(&i["html_url"]),
                    }))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// The repositories one installation of the app was given that the person can see, and
/// whether there are more than are listed. None come from an installation GitHub keeps
/// from this person, such as one of an organization that asks for its own sign-in.
async fn installed(api: &Api, id: i64) -> Result<(Vec<Value>, bool), ApiError> {
    let page = |n: i64| async move {
        api.get(&format!(
            "/user/installations/{id}/repositories?per_page=100&page={n}"
        ))
        .await
    };
    let (status, said) = page(1).await?;
    if matches!(status, 403 | 404) {
        return Ok((Vec::new(), true));
    }
    listed(status)?;
    let total = said["total_count"].as_i64().unwrap_or(0);
    let pages = (total + 99) / 100;
    let rest: Vec<(u16, Value)> = stream::iter(2..=pages.min(MAX_PAGES))
        .map(page)
        .buffer_unordered(LISTING)
        .try_collect()
        .await?;
    let mut found = Vec::new();
    for (status, said) in std::iter::once((status, said)).chain(rest) {
        listed(status)?;
        let list = said["repositories"].as_array();
        found.extend(list.into_iter().flatten().filter_map(repository_json));
    }
    Ok((found, pages > MAX_PAGES))
}

/// The repositories the person can link: the ones the app was given on each account.
/// The most recently pushed come first.
async fn repositories(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let account = account(&s, user.id).await?;
    let api = &account.api;
    let accounts = installations(api).await?;
    let ids: Vec<i64> = accounts
        .iter()
        .filter_map(|i| i["id"].as_i64())
        .take(MAX_INSTALLATIONS)
        .collect();
    let each: Vec<(Vec<Value>, bool)> = stream::iter(ids)
        .map(|id| installed(api, id))
        .buffer_unordered(LISTING)
        .try_collect()
        .await?;
    let mut more = accounts.len() > MAX_INSTALLATIONS || each.iter().any(|(_, more)| *more);
    let mut found: Vec<Value> = each.into_iter().flat_map(|(list, _)| list).collect();
    found.sort_by(|a, b| {
        b["pushedAt"]
            .as_str()
            .unwrap_or("")
            .cmp(a["pushedAt"].as_str().unwrap_or(""))
    });
    more |= found.len() > MAX_LISTED;
    found.truncate(MAX_LISTED);
    Ok(Json(json!({
        "login": account.login,
        "repositories": found,
        "accounts": accounts,
        "more": more,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_asks_for_code_access_and_no_webhook() {
        let m = manifest_for("https://chat.example.edu", "Example Chat", false);
        assert_eq!(m["default_permissions"]["contents"], "write");
        assert_eq!(m["default_permissions"]["metadata"], "read");
        assert!(m["default_permissions"]["administration"].is_null());
        assert_eq!(m["hook_attributes"]["active"], false);
        assert_eq!(
            m["callback_urls"][0],
            "https://chat.example.edu/api/github/callback"
        );
        assert_eq!(
            m["redirect_url"],
            "https://chat.example.edu/api/github/app/created"
        );
        assert_eq!(m["request_oauth_on_install"], false);
        let with = manifest_for("https://chat.example.edu", "Example Chat", true);
        assert_eq!(with["default_permissions"]["administration"], "write");
        let long = manifest_for("https://c.example", &"x".repeat(80), false);
        assert_eq!(long["name"].as_str().unwrap().chars().count(), 34);
    }

    #[test]
    fn only_pages_on_github_become_links() {
        assert_eq!(
            page(&json!("https://github.com/jen/gaudi")).as_deref(),
            Some("https://github.com/jen/gaudi")
        );
        for bad in [
            "javascript:alert(1)",
            "https://github.com.evil.example/x",
            "https://evil.example/https://github.com/",
            "https://github.com",
            "https://github.com/a b",
            "http://github.com/jen/gaudi",
        ] {
            assert_eq!(page(&json!(bad)), None, "{bad}");
        }
        assert_eq!(page(&Value::Null), None);
        assert_eq!(
            escaped(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }

    #[test]
    fn a_person_comes_back_only_to_a_page_of_this_site() {
        assert_eq!(back_to(Some("/projects/1/code")), "/projects/1/code");
        for bad in [
            "https://evil.example",
            "//evil.example",
            "/api/github",
            "/a\\b",
            "/projects#x",
            "/\t/evil.example",
            "",
        ] {
            assert_eq!(back_to(Some(bad)), SETTINGS, "{bad}");
        }
        assert_eq!(back_to(None), SETTINGS);
    }

    #[test]
    fn tokens_come_from_githubs_answer_with_their_lifetimes() {
        let now = chrono::Utc::now().timestamp();
        let t = Tokens::granted(&json!({"access_token":"ghu_a","expires_in":28800,"refresh_token":"ghr_b","refresh_token_expires_in":15897600})).unwrap();
        assert_eq!(t.access, "ghu_a");
        assert!(t.fresh());
        assert!((t.expires_at.unwrap() - now - 28800).abs() < 5);
        assert_eq!(t.refresh.as_deref(), Some("ghr_b"));
        // A token that does not expire has no lifetime and is always fresh.
        let forever = Tokens::granted(&json!({"access_token":"ghu_a"})).unwrap();
        assert!(forever.fresh() && forever.refresh.is_none());
        assert!(Tokens::granted(&json!({"error":"bad_verification_code"})).is_none());
        let old = Tokens {
            access: "x".into(),
            expires_at: Some(now + 30),
            ..Tokens::default()
        };
        assert!(!old.fresh());
    }

    #[test]
    fn logins_and_tokens_are_checked_before_they_reach_github() {
        assert!(valid_login("example-lab"));
        assert!(!valid_login("-x") && !valid_login("a/b") && !valid_login(""));
    }
}
