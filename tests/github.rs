//! GitHub connected once, end to end against real PostgreSQL and git, with a stand-in
//! for GitHub: its API and token endpoint over HTTP, its repositories as bare
//! repositories in a folder. An administrator makes the app, people connect, a
//! project is linked, and its code goes to GitHub and comes back.
use axum::{
    body::Body,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, Request, StatusCode},
    response::Response,
    routing::{delete, get, post},
    Form, Json, Router,
};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig, Identity},
    code::{
        self,
        repo::Repo,
        workspace::{Raw, Shell},
    },
    connections::Connections,
    router, AppState,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost";
const PASSWORD: &str = "fixture-only-password-42";

/// A chat's folder on this machine, run the way a workspace pod runs scripts.
struct Local(PathBuf);

impl Shell for Local {
    async fn exec(
        &self,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<Raw, String> {
        let dir = self.0.display().to_string();
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "mkdir -p '{dir}' && cd '{dir}' || exit 1\n{script}"
            ))
            .arg("sh")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut input = child.stdin.take().unwrap();
        if let Some(data) = stdin {
            input.write_all(data).await.map_err(|e| e.to_string())?;
        }
        drop(input);
        let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
        Ok(Raw {
            truncated: out.stdout.len() > limit,
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: out.status.code(),
        })
    }
}

impl Local {
    fn write(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Octo")
        .env("GIT_AUTHOR_EMAIL", "octo@github.example")
        .env("GIT_COMMITTER_NAME", "Octo")
        .env("GIT_COMMITTER_EMAIL", "octo@github.example")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The stand-in for GitHub.
#[derive(Clone)]
struct Hub {
    dir: PathBuf,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    /// Repositories by id, as "owner/name".
    repos: HashMap<i64, String>,
    /// The ones anybody can read.
    public: HashSet<i64>,
    pulls: Vec<Value>,
    refreshed: usize,
    /// How many renewals are being answered, and how many were at once at most.
    renewing: (usize, usize),
    revoked: Vec<String>,
    traded: Vec<HashMap<String, String>>,
    /// Tokens whose access was taken back.
    refused: HashSet<String>,
    /// Repositories GitHub answers about only once these let it.
    held: HashMap<String, Arc<tokio::sync::Semaphore>>,
}

impl Hub {
    /// GitHub takes its time over this repository until a permit is added.
    fn hold(&self, full: &str) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut seen = self.seen.lock().unwrap();
        seen.held.insert(full.into(), gate.clone());
        gate
    }
    async fn wait(&self, full: &str) {
        let gate = self.seen.lock().unwrap().held.get(full).cloned();
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
    }
    /// An empty repository, made on GitHub.
    fn make(&self, id: i64, full: &str) {
        std::fs::create_dir_all(self.bare(full)).unwrap();
        git(&self.bare(full), &["init", "-q", "--bare", "-b", "main"]);
        self.seen.lock().unwrap().repos.insert(id, full.into());
    }
    fn bare(&self, full: &str) -> PathBuf {
        self.dir.join(format!("{full}.git"))
    }
    fn tip(&self, full: &str, branch: &str) -> String {
        git(&self.bare(full), &["rev-parse", branch])
    }
    fn repo_json(&self, seen: &Seen, id: i64, full: &str) -> Value {
        json!({
            "id": id, "full_name": full, "private": !seen.public.contains(&id), "default_branch": "main",
            "html_url": format!("https://github.example/{full}"),
            "pushed_at": "2026-12-01T00:00:00Z", "permissions": {"push": true},
            "description": null,
        })
    }
    fn find(&self, full: &str) -> Option<Value> {
        let seen = self.seen.lock().unwrap();
        seen.repos
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(full))
            .map(|(id, name)| self.repo_json(&seen, *id, name))
    }
    /// A commit made on GitHub, by someone else.
    fn commit(&self, work: &Path, full: &str, file: &str, text: &str, message: &str) -> String {
        self.commit_on(work, full, "main", file, text, message)
    }
    fn commit_on(
        &self,
        work: &Path,
        full: &str,
        branch: &str,
        file: &str,
        text: &str,
        message: &str,
    ) -> String {
        let clone = work.join(Uuid::new_v4().to_string());
        git(
            work,
            &[
                "clone",
                "-q",
                self.bare(full).to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        if branch != "main" {
            git(&clone, &["checkout", "-q", branch]);
        }
        std::fs::write(clone.join(file), text).unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", message]);
        git(&clone, &["push", "-q", "origin", &format!("HEAD:{branch}")]);
        git(&clone, &["rev-parse", "HEAD"])
    }
    /// The repository moves to another name, as a rename on GitHub does.
    fn rename(&self, from: &str, to: &str) {
        std::fs::rename(self.bare(from), self.bare(to)).unwrap();
        for name in self.seen.lock().unwrap().repos.values_mut() {
            if name == from {
                *name = to.to_owned();
            }
        }
    }
}

/// Who a token belongs to: the stand-in's tokens carry the login, `ghu_jen_1`.
fn login_of(headers: &HeaderMap) -> Option<String> {
    let token = headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    if token.contains("gone") {
        return None;
    }
    token.split('_').nth(1).map(str::to_owned)
}

async fn hub_token(
    State(hub): State<Hub>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    if form.contains_key("refresh_token") {
        {
            let mut seen = hub.seen.lock().unwrap();
            seen.renewing.0 += 1;
            seen.renewing.1 = seen.renewing.1.max(seen.renewing.0);
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hub.seen.lock().unwrap().renewing.0 -= 1;
    }
    let mut seen = hub.seen.lock().unwrap();
    seen.traded.push(form.clone());
    if form.get("client_id").map(String::as_str) != Some("Iv1.fixture")
        || form.get("client_secret").map(String::as_str) != Some("fixture-client-secret")
    {
        return Json(json!({"error":"incorrect_client_credentials"}));
    }
    if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
        let refresh = form.get("refresh_token").cloned().unwrap_or_default();
        let Some(login) = refresh
            .strip_prefix("ghr_")
            .and_then(|r| r.split('_').next())
            .filter(|l| *l != "dead")
        else {
            return Json(json!({"error":"bad_refresh_token"}));
        };
        seen.refreshed += 1;
        let n = seen.refreshed;
        return Json(
            json!({"access_token":format!("ghu_{login}_r{n}"),"expires_in":28800,
                "refresh_token":format!("ghr_{login}_r{n}"),"refresh_token_expires_in":15897600,"token_type":"bearer","scope":""}),
        );
    }
    // A code names who signed in at GitHub. "short-" codes give a token that is
    // about to expire, "dead-" ones a refresh token GitHub will refuse.
    let code = form.get("code").cloned().unwrap_or_default();
    if form.get("code_verifier").is_none_or(|v| v.len() < 43) {
        return Json(json!({"error":"bad_verification_code"}));
    }
    match code.split_once('-') {
        Some(("code", login)) => Json(
            json!({"access_token":format!("ghu_{login}_1"),"expires_in":28800,
                "refresh_token":format!("ghr_{login}_1"),"refresh_token_expires_in":15897600}),
        ),
        Some(("short", login)) => Json(
            json!({"access_token":format!("ghu_{login}_1"),"expires_in":60,
                "refresh_token":format!("ghr_{login}_1"),"refresh_token_expires_in":15897600}),
        ),
        Some(("dead", login)) => Json(
            json!({"access_token":format!("ghu_{login}_1"),"expires_in":60,
                "refresh_token":"ghr_dead","refresh_token_expires_in":15897600}),
        ),
        _ => Json(json!({"error":"bad_verification_code"})),
    }
}

async fn hub_user(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    match login_of(&headers) {
        Some(login) => (
            StatusCode::OK,
            Json(
                json!({"id": 1000 + login.len() as i64, "login": login, "name": format!("{login} on GitHub")}),
            ),
        ),
        None => (StatusCode::UNAUTHORIZED, Json(json!({}))),
    }
}

async fn hub_installations(
    State(hub): State<Hub>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let Some(login) = login_of(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    };
    let token = headers["authorization"].to_str().unwrap().to_owned();
    if hub
        .seen
        .lock()
        .unwrap()
        .refused
        .contains(token.trim_start_matches("Bearer "))
    {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    if login == "outage" {
        return (StatusCode::BAD_GATEWAY, Json(json!({})));
    }
    (
        StatusCode::OK,
        Json(json!({"total_count":1,"installations":[{
            "id": 77, "account": {"login": login, "type": "User"}, "repository_selection": "selected",
            "html_url": "https://github.example/settings/installations/77",
        }]})),
    )
}

async fn hub_installed(
    State(hub): State<Hub>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Json<Value> {
    let login = login_of(&headers).unwrap_or_default();
    // "many" has 250 repositories, the newest of them on the last page.
    if login == "many" {
        let page: i64 = q["page"].parse().unwrap();
        let last = (page * 100).min(250);
        let repos: Vec<Value> = ((page - 1) * 100..last)
            .map(|n| json!({"id": n, "full_name": format!("many/r{n}"), "pushed_at": format!("2026-{n:04}")}))
            .collect();
        return Json(json!({"total_count": 250, "repositories": repos}));
    }
    let seen = hub.seen.lock().unwrap();
    let repos: Vec<Value> = seen
        .repos
        .iter()
        .filter(|(_, name)| name.starts_with(&format!("{login}/")))
        .map(|(id, name)| hub.repo_json(&seen, *id, name))
        .collect();
    Json(json!({"total_count": repos.len(), "repositories": repos}))
}

async fn hub_repo(
    State(hub): State<Hub>,
    headers: HeaderMap,
    UrlPath((owner, name)): UrlPath<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if login_of(&headers).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    hub.wait(&format!("{owner}/{name}")).await;
    match hub.find(&format!("{owner}/{name}")) {
        Some(repo) => (StatusCode::OK, Json(repo)),
        None => (StatusCode::NOT_FOUND, Json(json!({}))),
    }
}

async fn hub_repo_by_id(
    State(hub): State<Hub>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<i64>,
) -> (StatusCode, Json<Value>) {
    if login_of(&headers).is_none() {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    }
    let name = hub.seen.lock().unwrap().repos.get(&id).cloned();
    hub.wait(&name.unwrap_or_default()).await;
    let seen = hub.seen.lock().unwrap();
    match seen.repos.get(&id) {
        Some(name) => (StatusCode::OK, Json(hub.repo_json(&seen, id, name))),
        None => (StatusCode::NOT_FOUND, Json(json!({}))),
    }
}

async fn hub_create(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let Some(login) = login_of(&headers) else {
        return (StatusCode::UNAUTHORIZED, Json(json!({})));
    };
    let full = format!("{login}/{}", body["name"].as_str().unwrap());
    if hub.find(&full).is_some() {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({})));
    }
    let dir = hub.bare(&full);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "--bare", "-b", "main"]);
    let mut seen = hub.seen.lock().unwrap();
    let id = 500 + seen.repos.len() as i64;
    seen.repos.insert(id, full.clone());
    if body["private"] == false {
        seen.public.insert(id);
    }
    (StatusCode::CREATED, Json(hub.repo_json(&seen, id, &full)))
}

async fn hub_open_pull(
    State(hub): State<Hub>,
    UrlPath((owner, name)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut seen = hub.seen.lock().unwrap();
    if seen.pulls.iter().any(|p| p["head"] == body["head"]) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"errors":[{"message":"A pull request already exists"}]})),
        );
    }
    let n = seen.pulls.len() + 1;
    // The address is on another host: Chat hands out only links to GitHub itself.
    let pull = json!({"number": n, "html_url": format!("https://github.example/{owner}/{name}/pull/{n}"),
        "head": body["head"], "base": body["base"], "title": body["title"]});
    seen.pulls.push(pull.clone());
    (StatusCode::CREATED, Json(pull))
}

async fn hub_pulls(
    State(hub): State<Hub>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let seen = hub.seen.lock().unwrap();
    let head = q.get("head").cloned().unwrap_or_default();
    Json(Value::Array(
        seen.pulls
            .iter()
            .filter(|p| head.ends_with(&format!(":{}", p["head"].as_str().unwrap())))
            .cloned()
            .collect(),
    ))
}

async fn hub_convert(UrlPath(code): UrlPath<String>) -> (StatusCode, Json<Value>) {
    if code != "manifestcode1" {
        return (StatusCode::NOT_FOUND, Json(json!({})));
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": 4242, "slug": "example-chat-git", "name": "Example Chat Git",
            "client_id": "Iv1.fixture", "client_secret": "fixture-client-secret",
            "owner": {"login": "example-lab"}, "pem": "-----BEGIN RSA PRIVATE KEY-----\nnot kept\n",
            "webhook_secret": null,
            "permissions": {"contents":"write","metadata":"read","administration":"write"},
        })),
    )
}

async fn hub_revoke(
    State(hub): State<Hub>,
    UrlPath((_, what)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> StatusCode {
    // GitHub takes an authorization back only for a token that works.
    if body["access_token"]
        .as_str()
        .is_some_and(|t| t.starts_with("ghu_stale"))
    {
        return StatusCode::NOT_FOUND;
    }
    hub.seen.lock().unwrap().revoked.push(format!(
        "{what}:{}",
        body["access_token"].as_str().unwrap_or("")
    ));
    StatusCode::NO_CONTENT
}

struct Session {
    cookie: String,
    csrf: String,
    user: Identity,
}

async fn raw(app: &Router, method: &str, path: &str, body: Value, s: Option<&Session>) -> Response {
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("content-type", "application/json");
    if let Some(s) = s {
        r = r
            .header("cookie", &s.cookie)
            .header("x-csrf-token", &s.csrf);
    }
    app.clone()
        .oneshot(
            r.body(Body::from(if body.is_null() {
                String::new()
            } else {
                body.to_string()
            }))
            .unwrap(),
        )
        .await
        .unwrap()
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    s: &Session,
) -> (StatusCode, Value) {
    let response = raw(app, method, path, body, Some(s)).await;
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Where a trip back from GitHub sends the person.
async fn landed(app: &Router, path: &str, s: &Session) -> String {
    let response = raw(app, "GET", path, Value::Null, Some(s)).await;
    assert!(response.status().is_redirection(), "{}", response.status());
    response.headers()["location"].to_str().unwrap().to_owned()
}

async fn login(app: &Router, name: &str) -> Session {
    let response = raw(
        app,
        "POST",
        "/api/auth/login",
        json!({"username":name,"password":PASSWORD}),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    Session {
        cookie,
        csrf: body["csrfToken"].as_str().unwrap().to_owned(),
        user: serde_json::from_value(body["user"].clone()).unwrap(),
    }
}

fn param(url: &str, key: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

/// Connects a person's GitHub account: the trip out, and back with `code`.
async fn connect(app: &Router, s: &Session, code: &str, next: &str) -> String {
    let (status, trip) = call(app, "POST", "/api/github/connect", json!({"next": next}), s).await;
    assert_eq!(status, StatusCode::OK, "{trip}");
    let url = trip["url"].as_str().unwrap();
    assert!(url.contains("/login/oauth/authorize?"), "{url}");
    assert_eq!(param(url, "client_id"), "Iv1.fixture");
    assert_eq!(
        param(url, "redirect_uri"),
        "http://localhost/api/github/callback"
    );
    assert_eq!(param(url, "code_challenge_method"), "S256");
    assert!(param(url, "code_challenge").len() >= 43);
    let state = param(url, "state");
    landed(
        app,
        &format!("/api/github/callback?code={code}&state={state}"),
        s,
    )
    .await
}

async fn main_of(pool: &PgPool, project: Uuid) -> String {
    let mut db = pool.acquire().await.unwrap();
    Repo::load(&mut db, project)
        .await
        .unwrap()
        .main
        .clone()
        .unwrap()
}

async fn link_of(app: &Router, project: Uuid, s: &Session) -> Value {
    let (status, view) = call(
        app,
        "GET",
        &format!("/api/projects/{project}/code"),
        Value::Null,
        s,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    view["link"].clone()
}

/// Where GitHub is comes from the environment, so one test at a time has a stand-in.
static HUB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The stand-in, Chat, and Jen's group project, which Kim is in too.
struct World {
    dirs: tempfile::TempDir,
    hub: Hub,
    /// Where the stand-in is.
    address: String,
    state: AppState,
    app: Router,
    admin: Session,
    jen: Session,
    kim: Session,
    project: Uuid,
    _one: tokio::sync::MutexGuard<'static, ()>,
}

async fn world(pool: &PgPool) -> World {
    let one = HUB.lock().await;
    let dirs = tempfile::tempdir().unwrap();
    let hub = Hub {
        dir: dirs.path().join("hub"),
        seen: Arc::default(),
    };
    std::fs::create_dir_all(&hub.dir).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let served = Router::new()
        .route("/login/oauth/access_token", post(hub_token))
        .route("/user", get(hub_user))
        .route("/user/installations", get(hub_installations))
        .route("/user/installations/{id}/repositories", get(hub_installed))
        .route("/user/repos", post(hub_create))
        .route("/repos/{owner}/{name}", get(hub_repo))
        .route("/repositories/{id}", get(hub_repo_by_id))
        .route(
            "/repos/{owner}/{name}/pulls",
            post(hub_open_pull).get(hub_pulls),
        )
        .route("/app-manifests/{code}/conversions", post(hub_convert))
        .route("/applications/{client}/{what}", delete(hub_revoke))
        .with_state(hub.clone());
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    std::env::set_var("OBLETH_CHAT_GITHUB_API", &address);
    std::env::set_var("OBLETH_CHAT_GITHUB_WEB", &address);
    std::env::set_var(
        "OBLETH_CHAT_GITHUB_GIT",
        format!("file://{}", hub.dir.display()),
    );

    let auth = Auth::new(
        pool.clone(),
        AuthConfig {
            origin: ORIGIN.into(),
            session_hours: 12,
            bootstrap_username: Some("test-admin".into()),
            bootstrap_password: Some(PASSWORD.into()),
            oidc: None,
            login_rate_per_minute: 1000,
            ..AuthConfig::default()
        },
    )
    .await
    .unwrap();
    let mut state = AppState::new(auth, pool.clone(), None, 4);
    state.connections =
        Some(Connections::new(pool.clone(), b"fixture key material", true).unwrap());
    let app = router(state.clone(), "branding".into());
    let admin = login(&app, "test-admin").await;
    for name in ["jen", "kim"] {
        let (status, _) = call(
            &app,
            "POST",
            "/api/admin/users",
            json!({"username":name,"password":PASSWORD,"displayName":name,"role":"user"}),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let jen = login(&app, "jen").await;
    let kim = login(&app, "kim").await;
    let (_, g) = call(
        &app,
        "POST",
        "/api/admin/groups",
        json!({"name":"Lab"}),
        &admin,
    )
    .await;
    let group = g["group"]["id"].as_str().unwrap().to_owned();
    for s in [&jen, &kim] {
        call(
            &app,
            "PUT",
            &format!("/api/admin/groups/{group}/members/{}", s.user.id),
            Value::Null,
            &admin,
        )
        .await;
    }
    let (_, made) = call(
        &app,
        "POST",
        "/api/projects",
        json!({"name":"Gaudi benchmarks","scope":"group","groupId":group}),
        &jen,
    )
    .await;
    let project = made["project"]["id"].as_str().unwrap().parse().unwrap();
    World {
        dirs,
        hub,
        address,
        state,
        app,
        admin,
        jen,
        kim,
        project,
        _one: one,
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_project_is_linked_to_a_repository_and_pushes_and_pulls(pool: PgPool) {
    let World {
        dirs,
        hub,
        address,
        state,
        app,
        admin,
        jen,
        kim,
        project: p,
        _one,
    } = world(&pool).await;
    let chat = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1,$2,'Work','m',$3)")
        .bind(chat)
        .bind(jen.user.id)
        .bind(p)
        .execute(&pool)
        .await
        .unwrap();
    let work = Local(dirs.path().join("jen"));
    let code_path = format!("/api/projects/{p}/code");

    // Before an administrator sets GitHub up, nobody can connect.
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &jen).await;
    assert_eq!(view["available"], true);
    assert!(view["app"].is_null() && view["account"].is_null() && view["setup"].is_null());
    let (status, _) = call(&app, "POST", "/api/github/connect", json!({}), &jen).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // The administrator makes the GitHub App: a form to post to GitHub, and back
    // with a code Chat trades for the app's client id and secret.
    let (status, _) = call(&app, "POST", "/api/github/app/manifest", json!({}), &jen).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, form) = call(
        &app,
        "POST",
        "/api/github/app/manifest",
        json!({"organization":"example-lab","createRepositories":true}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    // The page that leaves for GitHub is the administrator's alone, and the only
    // page of Chat that may post a form to GitHub.
    let start = form["url"].as_str().unwrap();
    assert!(start.starts_with("/api/github/app/start?state="), "{start}");
    let other = landed(&app, start, &jen).await;
    assert!(other.ends_with("github=expired"), "{other}");
    let response = raw(&app, "GET", start, Value::Null, Some(&admin)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let policy = response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        policy.contains(&format!("form-action {address};")),
        "{policy}"
    );
    assert!(policy.starts_with("default-src 'none';"), "{policy}");
    let page = String::from_utf8(
        axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let attribute = |name: &str| {
        let from = page.find(&format!("{name}=\"")).unwrap() + name.len() + 2;
        let value = &page[from..from + page[from..].find('"').unwrap()];
        value
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    };
    let action = attribute("action");
    let action = action.as_str();
    assert!(
        action.starts_with(&format!(
            "{address}/organizations/example-lab/settings/apps/new?state="
        )),
        "{action}"
    );
    let manifest: Value = serde_json::from_str(&attribute("value")).unwrap();
    assert_eq!(
        manifest["redirect_url"],
        "http://localhost/api/github/app/created"
    );
    assert_eq!(manifest["default_permissions"]["administration"], "write");
    let state_value = param(action, "state");
    // Only the administrator who started it comes back with it, once.
    let stolen = landed(
        &app,
        &format!("/api/github/app/created?code=manifestcode1&state={state_value}"),
        &jen,
    )
    .await;
    assert!(stolen.ends_with("github=expired"), "{stolen}");
    let back = landed(
        &app,
        &format!("/api/github/app/created?code=manifestcode1&state={state_value}"),
        &admin,
    )
    .await;
    assert_eq!(back, "/settings/admin/system?github=app");
    let again = landed(
        &app,
        &format!("/api/github/app/created?code=manifestcode1&state={state_value}"),
        &admin,
    )
    .await;
    assert!(again.ends_with("github=expired"), "{again}");
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &admin).await;
    assert_eq!(view["app"]["slug"], "example-chat-git");
    assert_eq!(view["app"]["createsRepositories"], true);
    assert_eq!(
        view["app"]["installUrl"],
        format!("{address}/apps/example-chat-git/installations/new")
    );
    assert_eq!(
        view["setup"]["callbackUrl"],
        "http://localhost/api/github/callback"
    );
    // The secret is sealed, and the app's private key is not kept at all.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT client_secret FROM github_app")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&stored).contains("fixture-client-secret"));

    // Jen connects. Someone else cannot finish her trip; she can, once.
    let (_, trip) = call(&app, "POST", "/api/github/connect", json!({}), &jen).await;
    let jens = param(trip["url"].as_str().unwrap(), "state");
    let other = landed(
        &app,
        &format!("/api/github/callback?code=code-kim&state={jens}"),
        &kim,
    )
    .await;
    assert!(other.ends_with("github=expired"), "{other}");
    let cancelled = landed(
        &app,
        &format!("/api/github/callback?error=access_denied&state={jens}"),
        &jen,
    )
    .await;
    assert_eq!(cancelled, "/settings/mcp?github=cancelled");
    let back = connect(&app, &jen, "short-jen", &format!("/projects/{p}/code")).await;
    assert_eq!(back, format!("/projects/{p}/code?github=connected"));
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &jen).await;
    assert_eq!(view["account"]["login"], "jen");
    assert_eq!(view["account"]["status"], "connected");
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT tokens FROM github_accounts WHERE owner_id = $1")
            .bind(jen.user.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("ghu_"));
    // A page that is not this site's is not somewhere to come back to.
    let elsewhere = connect(&app, &jen, "short-jen", "https://evil.example/").await;
    assert_eq!(elsewhere, "/settings/mcp?github=connected");

    // Her token was about to expire: the first use renews it, once, however many
    // requests come at the same moment, and also when the first of them is gone.
    let gone = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        call(&app, "GET", "/api/github/repositories", Value::Null, &jen),
    )
    .await;
    assert!(gone.is_err());
    let many = (0..30).map(|_| call(&app, "GET", "/api/github/repositories", Value::Null, &jen));
    for (status, said) in futures_util::future::join_all(many).await {
        assert_eq!(status, StatusCode::OK, "{said}");
    }
    let (status, listed) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["login"], "jen");
    assert_eq!(listed["repositories"], json!([]));
    assert_eq!(listed["accounts"][0]["login"], "jen");
    assert_eq!(hub.seen.lock().unwrap().refreshed, 1);

    // The project gets code, then a new repository, which receives it at once.
    work.write("plot.py", "a = 1\nb = 2\n");
    code::sync_chat(&pool, &work, &jen.user, p, chat, Some("Start"))
        .await
        .unwrap();
    let (status, refused) = call(
        &app,
        "PUT",
        &format!("{code_path}/link"),
        json!({"create":{"name":"gaudi"}}),
        &kim,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, linked) = call(
        &app,
        "PUT",
        &format!("{code_path}/link"),
        json!({"create":{"name":"gaudi","private":true}}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["created"], true);
    assert_eq!(linked["link"]["repository"], "jen/gaudi");
    assert_eq!(linked["link"]["branch"], "main");
    assert_eq!(linked["link"]["toPush"], 0);
    assert_eq!(hub.tip("jen/gaudi", "main"), main_of(&pool, p).await);
    let (_, listed) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(listed["repositories"][0]["fullName"], "jen/gaudi");

    // A member without a GitHub connection is told to connect.
    let (status, said) = call(
        &app,
        "POST",
        &format!("{code_path}/push"),
        Value::Null,
        &kim,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_connect", "{said}");

    // A Sync adds a commit: one to push, counted without asking GitHub.
    work.write("plot.py", "a = 1\nb = 3\n");
    code::sync_chat(&pool, &work, &jen.user, p, chat, Some("Change b"))
        .await
        .unwrap();
    let link = link_of(&app, p, &kim).await;
    assert_eq!((&link["toPush"], &link["toPull"]), (&json!(1), &json!(0)));
    assert_eq!(link["mine"], false);
    let (status, pushed) = call(
        &app,
        "POST",
        &format!("{code_path}/push"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pushed}");
    assert_eq!(pushed["pushed"], 1);
    assert_eq!(hub.tip("jen/gaudi", "main"), main_of(&pool, p).await);

    // Someone commits on GitHub. A check sees it, Push asks for a Pull, Pull
    // brings it in as it is.
    let theirs = hub.commit(
        dirs.path(),
        "jen/gaudi",
        "README.md",
        "# Gaudi\n",
        "Add a readme",
    );
    let (_, checked) = call(
        &app,
        "POST",
        &format!("{code_path}/link/check"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(checked["link"]["toPull"], 1);
    assert_eq!(checked["link"]["remoteTip"], theirs);
    let (status, said) = call(
        &app,
        "POST",
        &format!("{code_path}/push"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_behind", "{said}");
    let (status, pulled) = call(
        &app,
        "POST",
        &format!("{code_path}/pull"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pulled}");
    assert_eq!(
        (&pulled["pulled"], &pulled["merged"]),
        (&json!(1), &json!(false))
    );
    assert_eq!(main_of(&pool, p).await, theirs);
    assert_eq!(pulled["link"]["toPull"], 0);
    // The chat's next Sync brings GitHub's commit into its workspace.
    code::sync_chat(&pool, &work, &jen.user, p, chat, None)
        .await
        .unwrap();
    assert!(work.0.join("README.md").exists());

    // Both sides move, in different files: Pull combines them in a commit of Jen's.
    work.write("notes.txt", "first\n");
    code::sync_chat(&pool, &work, &jen.user, p, chat, Some("Notes"))
        .await
        .unwrap();
    hub.commit(
        dirs.path(),
        "jen/gaudi",
        "LICENSE",
        "MIT\n",
        "Add a license",
    );
    let (status, pulled) = call(
        &app,
        "POST",
        &format!("{code_path}/pull"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pulled}");
    assert_eq!(pulled["merged"], true);
    assert_eq!(pulled["link"]["toPush"], 2);
    let (_, log) = call(&app, "GET", &format!("{code_path}/log"), Value::Null, &jen).await;
    assert_eq!(log["commits"][0]["subject"], "Bring in changes from GitHub");
    assert_eq!(log["commits"][0]["parents"].as_array().unwrap().len(), 2);
    assert_eq!(log["commits"][0]["author"], "jen");

    // With the link set to push after every Sync, a Sync reaches GitHub by itself.
    // Kim has not connected GitHub, so there is nobody to push as for her.
    let (status, said) = call(
        &app,
        "PATCH",
        &format!("{code_path}/link"),
        json!({"autoPush":true}),
        &kim,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_connect", "{said}");
    let (_, changed) = call(
        &app,
        "PATCH",
        &format!("{code_path}/link"),
        json!({"autoPush":true}),
        &jen,
    )
    .await;
    assert_eq!(changed["link"]["autoPush"], true);
    code::sync_chat(&pool, &work, &jen.user, p, chat, None)
        .await
        .unwrap();
    work.write("notes.txt", "first\nsecond\n");
    let synced = code::sync_chat(&pool, &work, &jen.user, p, chat, Some("More notes"))
        .await
        .unwrap();
    code::shared(&state, &jen.user, p, &synced);
    let main = main_of(&pool, p).await;
    for _ in 0..100 {
        if hub.tip("jen/gaudi", "main") == main {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(hub.tip("jen/gaudi", "main"), main);
    let link = link_of(&app, p, &jen).await;
    assert_eq!(link["toPush"], 0);
    assert!(link["pushError"].is_null());

    // The repository is renamed on GitHub: the link follows it.
    hub.rename("jen/gaudi", "jen/gaudi-bench");
    let (status, checked) = call(
        &app,
        "POST",
        &format!("{code_path}/link/check"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["link"]["repository"], "jen/gaudi-bench");

    // Nobody can hand Chat a personal token any more: Kim connects her own account
    // the same way, and pushes as herself.
    let (status, _) = call(
        &app,
        "PUT",
        "/api/github/token",
        json!({"token":"ghp_kim_0000000000"}),
        &kim,
    )
    .await;
    assert!(
        status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
        "{status}"
    );
    connect(&app, &kim, "code-kim", "/settings/mcp").await;
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &kim).await;
    assert_eq!(view["account"]["login"], "kim");
    let (status, pushed) = call(
        &app,
        "POST",
        &format!("{code_path}/push"),
        Value::Null,
        &kim,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pushed}");
    assert_eq!(pushed["pushed"], 0);

    // The same lines change on both sides: Pull stops and names the file, and the
    // project's code goes to a branch of its own with a pull request.
    work.write("plot.py", "a = 1\nb = 4\n");
    code::sync_chat(&pool, &work, &jen.user, p, chat, Some("b is 4"))
        .await
        .unwrap();
    hub.commit(
        dirs.path(),
        "jen/gaudi-bench",
        "plot.py",
        "a = 1\nb = 5\n",
        "b is 5",
    );
    // The push after that Sync could not go through, and the link says why.
    code::link::after_sync(&state, &jen.user, p);
    let mut why = Value::Null;
    for _ in 0..100 {
        why = link_of(&app, p, &jen).await["pushError"].clone();
        if !why.is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(why.as_str().unwrap().contains("Pull"), "{why}");
    let before = main_of(&pool, p).await;
    let (status, said) = call(
        &app,
        "POST",
        &format!("{code_path}/pull"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_conflict", "{said}");
    assert!(
        said["error"]["message"]
            .as_str()
            .unwrap()
            .contains("plot.py"),
        "{said}"
    );
    assert_eq!(main_of(&pool, p).await, before);
    let (status, opened) = call(
        &app,
        "POST",
        &format!("{code_path}/pull-request"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let branch = format!("chat/gaudi-benchmarks-{}", &p.simple().to_string()[..8]);
    assert_eq!(opened["branch"], branch);
    assert_eq!(opened["existing"], false);
    assert!(opened["left"].is_null());
    assert_eq!(opened["url"], format!("{address}/jen/gaudi-bench/pull/1"));
    assert_eq!(hub.tip("jen/gaudi-bench", &branch), before);
    let (_, opened) = call(
        &app,
        "POST",
        &format!("{code_path}/pull-request"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(opened["existing"], true);
    assert_eq!(opened["url"], format!("{address}/jen/gaudi-bench/pull/1"));
    // Someone settles the conflict on that branch. What they did stays: the next pull
    // request comes from a branch of its own, and a new Sync goes to that one.
    let settled = hub.commit_on(
        dirs.path(),
        "jen/gaudi-bench",
        &branch,
        "plot.py",
        "a = 1\nb = 45\n",
        "Settle b",
    );
    for existing in [false, true] {
        let (status, opened) = call(
            &app,
            "POST",
            &format!("{code_path}/pull-request"),
            Value::Null,
            &jen,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        assert_eq!(opened["branch"], format!("{branch}-2"));
        assert_eq!(opened["left"], branch);
        assert_eq!(opened["existing"], existing);
        assert_eq!(hub.tip("jen/gaudi-bench", &branch), settled);
        let main = main_of(&pool, p).await;
        assert_eq!(hub.tip("jen/gaudi-bench", &format!("{branch}-2")), main);
        work.write("more.txt", &format!("{existing}\n"));
        code::sync_chat(&pool, &work, &jen.user, p, chat, Some("More"))
            .await
            .unwrap();
    }

    // A repository with other history cannot be linked.
    let other = hub.bare("jen/other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "--bare", "-b", "main"]);
    hub.seen
        .lock()
        .unwrap()
        .repos
        .insert(900, "jen/other".into());
    hub.commit(dirs.path(), "jen/other", "x.txt", "x\n", "Something else");
    let (status, said) = call(
        &app,
        "PUT",
        &format!("{code_path}/link"),
        json!({"repository":"https://github.com/jen/other"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert_eq!(
        link_of(&app, p, &jen).await["repository"],
        "jen/gaudi-bench"
    );
    let (status, _) = call(
        &app,
        "PUT",
        &format!("{code_path}/link"),
        json!({"repository":"jen/nothing-here"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for bad in [
        json!({"repository":"jen/other","branch":"-x"}),
        json!({}),
        json!({"repository":"../x"}),
    ] {
        let (status, _) = call(&app, "PUT", &format!("{code_path}/link"), bad, &jen).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // An empty project starts from a repository by linking it: its code comes with it.
    let (_, made) = call(
        &app,
        "POST",
        "/api/projects",
        json!({"name":"From GitHub"}),
        &jen,
    )
    .await;
    let q: Uuid = made["project"]["id"].as_str().unwrap().parse().unwrap();
    let (status, linked) = call(
        &app,
        "PUT",
        &format!("/api/projects/{q}/code/link"),
        json!({"repository":"jen/other"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["pulled"], 1);
    assert_eq!(
        (&linked["link"]["toPull"], &linked["link"]["toPush"]),
        (&json!(0), &json!(0))
    );
    let (status, pulled) = call(
        &app,
        "POST",
        &format!("/api/projects/{q}/code/pull"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pulled}");
    assert_eq!(pulled["pulled"], 0);
    assert_eq!(main_of(&pool, q).await, hub.tip("jen/other", "main"));
    let (_, view) = call(
        &app,
        "GET",
        &format!("/api/projects/{q}/code"),
        Value::Null,
        &jen,
    )
    .await;
    assert!(view["origin"]["url"]
        .as_str()
        .unwrap()
        .ends_with("/jen/other"));
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/api/projects/{q}/code/link"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(link_of(&app, q, &jen).await.is_null());

    // From a chat, Jen picks a repository to work on: she gets a project named
    // after it, linked to it and holding its code. Picking it again is the same
    // project, not a second one.
    let projects = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM projects p JOIN users u ON u.id = p.owner_id WHERE u.username = 'jen'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = projects(pool.clone()).await;
    let (status, picked) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"repository":"jen/other"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{picked}");
    assert_eq!(
        (
            &picked["made"],
            &picked["pulled"],
            &picked["project"]["name"]
        ),
        (&json!(true), &json!(1), &json!("other"))
    );
    assert_eq!(picked["link"]["repository"], "jen/other");
    assert_eq!(picked["link"]["toPull"], 0);
    let r: Uuid = picked["project"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(main_of(&pool, r).await, hub.tip("jen/other", "main"));
    let (status, again) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"repository":"https://github.com/jen/other"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["made"], &again["project"]["id"]),
        (&json!(false), &picked["project"]["id"])
    );
    assert_eq!(projects(pool.clone()).await, before + 1);
    // A first import that was cut off left a linked project without code: picking the
    // repository again brings the code in.
    sqlx::query("DELETE FROM project_code WHERE project_id = $1")
        .bind(r)
        .execute(&pool)
        .await
        .unwrap();
    for table in ["project_code_bundles", "project_code_tips"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE project_id = $1"
        )))
        .bind(r)
        .execute(&pool)
        .await
        .unwrap();
    }
    let (status, again) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"repository":"jen/other"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["made"], &again["pulled"]),
        (&json!(false), &json!(1))
    );
    assert_eq!(main_of(&pool, r).await, hub.tip("jen/other", "main"));

    // Nothing is pushed to a public repository before someone agreed to it, once. One
    // that becomes public is no longer pushed to by itself.
    let link_path = format!("/api/projects/{r}/code/link");
    let push_path = format!("/api/projects/{r}/code/push");
    let auto = |public: bool| json!({"autoPush":true,"public":public});
    let (_, on) = call(&app, "PATCH", &link_path, json!({"autoPush":true}), &jen).await;
    assert_eq!(on["link"]["autoPush"], true, "{on}");
    hub.seen.lock().unwrap().public.insert(900);
    let check_path = format!("{link_path}/check");
    let (_, seen) = call(&app, "POST", &check_path, Value::Null, &jen).await;
    assert_eq!(
        (&seen["link"]["private"], &seen["link"]["autoPush"]),
        (&json!(false), &json!(false)),
        "{seen}"
    );
    assert!(seen["link"]["pushError"]
        .as_str()
        .unwrap()
        .contains("public now"));
    for (method, path, body) in [
        ("PATCH", &link_path, auto(false)),
        ("POST", &push_path, Value::Null),
        (
            "POST",
            &format!("/api/projects/{r}/code/pull-request"),
            Value::Null,
        ),
    ] {
        let (status, said) = call(&app, method, path, body, &jen).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(said["error"]["code"], "github_public", "{said}");
    }
    let agreed = format!("{push_path}?public=true");
    let (status, said) = call(&app, "POST", &agreed, Value::Null, &jen).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let (status, said) = call(&app, "POST", &push_path, Value::Null, &jen).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let (_, on) = call(&app, "PATCH", &link_path, auto(false), &jen).await;
    assert_eq!(on["link"]["autoPush"], true, "{on}");

    // A Sync that changes what GitHub runs by itself waits for a person to push it;
    // others go on.
    let side = Local(dirs.path().join("side"));
    let side_chat = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1,$2,'Side','m',$3)")
        .bind(side_chat)
        .bind(jen.user.id)
        .bind(r)
        .execute(&pool)
        .await
        .unwrap();
    let sync = |file: &'static str| {
        let (pool, side, jen, state) = (&pool, &side, &jen, &state);
        async move {
            code::sync_chat(pool, side, &jen.user, r, side_chat, None)
                .await
                .unwrap();
            side.write(file, "x\n");
            let synced = code::sync_chat(pool, side, &jen.user, r, side_chat, Some(file))
                .await
                .unwrap();
            code::shared(state, &jen.user, r, &synced);
        }
    };
    let settles = |want: &'static str| {
        let (app, jen) = (&app, &jen);
        async move {
            let mut link = Value::Null;
            for _ in 0..100 {
                link = link_of(app, r, jen).await;
                let error = link["pushError"].as_str().unwrap_or("");
                if link["toPush"] == 0 || (!want.is_empty() && error.contains(want)) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            link
        }
    };
    let gone_on = |tip: String| assert_eq!(hub.tip("jen/other", "main"), tip);
    sync("plain.txt").await;
    let link = settles("").await;
    assert_eq!(link["toPush"], 0, "{link}");
    let plain = main_of(&pool, r).await;
    gone_on(plain.clone());
    sync(".github/workflows/ci.yml").await;
    let link = settles(".github").await;
    assert_eq!(link["toPush"], 1, "{link}");
    assert!(link["pushError"].as_str().unwrap().contains(".github"));
    gone_on(plain);
    let (status, said) = call(&app, "POST", &push_path, Value::Null, &jen).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert!(said["link"]["pushError"].is_null());
    gone_on(main_of(&pool, r).await);

    // A new repository can be made from the chat as well.
    let (status, fresh) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"create":{"name":"fresh-start","private":true}}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fresh}");
    assert_eq!(
        (&fresh["made"], &fresh["created"], &fresh["project"]["name"]),
        (&json!(true), &json!(true), &json!("fresh-start"))
    );
    assert_eq!(fresh["link"]["repository"], "jen/fresh-start");
    assert!(hub.find("jen/fresh-start").is_some());
    assert_eq!(projects(pool.clone()).await, before + 2);

    // A repository that cannot be reached leaves no project behind, and someone
    // who has not connected GitHub is told to.
    let (status, said) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"repository":"jen/nothing-here"}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
    assert_eq!(projects(pool.clone()).await, before + 2);
    let (status, said) = call(
        &app,
        "POST",
        "/api/github/project",
        json!({"repository":"jen/other"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert_eq!(said["error"]["code"], "github_connect");

    // Disconnecting takes Chat's authorization back at GitHub and forgets the tokens, and
    // that Jen's Syncs go on to it.
    assert_eq!(link_of(&app, r, &jen).await["autoPush"], true);
    let (status, gone) = call(&app, "DELETE", "/api/github/account", Value::Null, &jen).await;
    assert_eq!(status, StatusCode::OK);
    assert!(gone["account"].is_null());
    assert_eq!(gone["revoked"], true);
    assert_eq!(link_of(&app, r, &jen).await["autoPush"], false);
    assert!(hub
        .seen
        .lock()
        .unwrap()
        .revoked
        .iter()
        .any(|r| r.starts_with("grant:ghu_jen_")));
    let (status, said) = call(
        &app,
        "POST",
        &format!("{code_path}/push"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_connect");

    // GitHub takes an authorization back only for a token that works: an expired one is
    // renewed first, and when that fails the answer does not claim it is gone.
    connect(&app, &jen, "dead-stale", "/settings/mcp").await;
    let (_, gone) = call(&app, "DELETE", "/api/github/account", Value::Null, &jen).await;
    assert_eq!(gone["revoked"], false, "{gone}");
    connect(&app, &jen, "short-late", "/settings/mcp").await;
    let (_, gone) = call(&app, "DELETE", "/api/github/account", Value::Null, &jen).await;
    assert_eq!(gone["revoked"], true, "{gone}");
    assert!(hub
        .seen
        .lock()
        .unwrap()
        .revoked
        .iter()
        .any(|r| r.starts_with("grant:ghu_late_r")));
    // An outage at GitHub is not "no repositories", and all pages are listed.
    connect(&app, &jen, "code-outage", "/settings/mcp").await;
    let (status, _) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &jen).await;
    assert_eq!(view["account"]["status"], "connected");
    connect(&app, &jen, "code-many", "/settings/mcp").await;
    let (_, listed) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(listed["repositories"].as_array().unwrap().len(), 250);
    assert_eq!(listed["repositories"][0]["fullName"], "many/r249");
    assert_eq!(listed["more"], false);
    // Access taken back at GitHub ends the connection at the first refusal.
    hub.seen.lock().unwrap().refused.insert("ghu_many_1".into());
    let (status, said) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_connect");
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &jen).await;
    assert_eq!(view["account"]["status"], "reconnect");

    // A refresh token GitHub refuses ends the connection: connect again.
    connect(&app, &jen, "dead-jen", "/settings/mcp").await;
    let (status, said) = call(&app, "GET", "/api/github/repositories", Value::Null, &jen).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(said["error"]["code"], "github_connect");
    let (_, view) = call(&app, "GET", "/api/github", Value::Null, &jen).await;
    assert_eq!(view["account"]["status"], "reconnect");

    // Removing the app ends the connections made through it: their tokens are
    // dropped and taken back at GitHub.
    connect(&app, &jen, "code-jenagain", "/settings/mcp").await;
    let (status, _) = call(&app, "DELETE", "/api/github/app", Value::Null, &kim).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, view) = call(&app, "DELETE", "/api/github/app", Value::Null, &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(view["app"].is_null());
    for s in [&jen, &kim] {
        let (_, view) = call(&app, "GET", "/api/github", Value::Null, s).await;
        assert_eq!(view["account"]["status"], "reconnect");
    }
    let kept: Vec<(String, i32)> =
        sqlx::query_as("SELECT kind, OCTET_LENGTH(tokens) FROM github_accounts ORDER BY kind")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(
        kept.iter()
            .all(|(kind, length)| kind == "app" && *length == 0),
        "{kept:?}"
    );
    for _ in 0..100 {
        if hub
            .seen
            .lock()
            .unwrap()
            .revoked
            .iter()
            .any(|r| r == "grant:ghu_jenagain_1")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(hub
        .seen
        .lock()
        .unwrap()
        .revoked
        .iter()
        .any(|r| r == "grant:ghu_jenagain_1"));
    // An app made by hand is entered with its name, client id and secret.
    let (status, view) = call(
        &app,
        "PUT",
        "/api/github/app",
        json!({"slug":"https://github.com/apps/hand-made","clientId":"Iv1.fixture","clientSecret":"fixture-client-secret"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["app"]["slug"], "hand-made");
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE action LIKE 'github.%' ORDER BY created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        actions,
        ["github.app.set", "github.app.removed", "github.app.set"]
    );
    // Every trade with GitHub's token endpoint carried the app's own id and secret.
    let seen = hub.seen.lock().unwrap();
    assert!(seen.traded.len() >= 4);
    assert_eq!(seen.renewing, (0, 1), "one renewal at a time per person");
    assert!(seen
        .traded
        .iter()
        .all(|form| form.get("client_id").map(String::as_str) == Some("Iv1.fixture")));
}

/// A chat in the project with a folder of its own, whose Syncs go through `synced`.
async fn chat_of(pool: &PgPool, world: &World, who: &Session, folder: &str) -> (Local, Uuid) {
    let chat = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1,$2,'Work','m',$3)")
        .bind(chat)
        .bind(who.user.id)
        .bind(world.project)
        .execute(pool)
        .await
        .unwrap();
    (Local(world.dirs.path().join(folder)), chat)
}

/// Saves `file` in the chat and syncs it, as the Sync button does.
async fn synced(
    pool: &PgPool,
    world: &World,
    who: &Session,
    chat: &(Local, Uuid),
    file: &str,
) -> String {
    let project = world.project;
    code::sync_chat(pool, &chat.0, &who.user, project, chat.1, None)
        .await
        .unwrap();
    chat.0.write(file, "x\n");
    let done = code::sync_chat(pool, &chat.0, &who.user, project, chat.1, Some(file))
        .await
        .unwrap();
    code::shared(&world.state, &who.user, project, &done);
    main_of(pool, project).await
}

/// The project linked to `jen/first` holding its first file, with `jen/second` empty.
async fn linked(pool: &PgPool) -> (World, (Local, Uuid)) {
    let world = world(pool).await;
    let app_made = json!({"slug":"example-chat-git","clientId":"Iv1.fixture","clientSecret":"fixture-client-secret"});
    let (status, said) = call(&world.app, "PUT", "/api/github/app", app_made, &world.admin).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    connect(&world.app, &world.jen, "code-jen", "/settings/mcp").await;
    connect(&world.app, &world.kim, "code-kim", "/settings/mcp").await;
    world.hub.make(901, "jen/first");
    world.hub.make(902, "jen/second");
    let chat = chat_of(pool, &world, &world.jen, "jen").await;
    synced(pool, &world, &world.jen, &chat, "one.txt").await;
    let (status, said) = relink(&world, "jen/first").await;
    assert_eq!(status, StatusCode::OK, "{said}");
    (world, chat)
}

fn code_path(world: &World) -> String {
    format!("/api/projects/{}/code", world.project)
}

async fn relink(world: &World, repository: &str) -> (StatusCode, Value) {
    call(
        &world.app,
        "PUT",
        &format!("{}/link", code_path(world)),
        json!({"repository": repository}),
        &world.jen,
    )
    .await
}

/// The branch's tip on GitHub, or nothing while it has no commits.
fn holds(hub: &Hub, full: &str) -> String {
    git(
        &hub.bare(full),
        &["for-each-ref", "--format=%(objectname)", "refs/heads/main"],
    )
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("never happened: {what}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_sync_goes_on_to_github_only_for_who_chose_that(pool: PgPool) {
    let (world, jens) = linked(&pool).await;
    let World {
        hub,
        app,
        jen,
        kim,
        project,
        ..
    } = &world;
    let link_path = format!("{}/link", code_path(&world));
    let choose = |who, on: bool| call(app, "PATCH", &link_path, json!({"autoPush": on}), who);
    let kims = chat_of(&pool, &world, kim, "kim").await;

    // The owner's choice is the owner's: Kim's Sync stays, and nothing is said about it.
    let (_, on) = choose(jen, true).await;
    assert_eq!(on["link"]["autoPush"], true, "{on}");
    assert_eq!(link_of(app, *project, kim).await["autoPush"], false);
    synced(&pool, &world, kim, &kims, "two.txt").await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(holds(hub, "jen/first"), "");
    let link = link_of(app, *project, kim).await;
    assert_eq!(
        (&link["toPush"], &link["pushError"]),
        (&json!(2), &Value::Null),
        "{link}"
    );
    let main = synced(&pool, &world, jen, &jens, "three.txt").await;
    until("Jen's push", || holds(hub, "jen/first") == main).await;

    // Kim chooses for herself, without being the owner.
    let (status, on) = choose(kim, true).await;
    assert_eq!(status, StatusCode::OK, "{on}");
    assert_eq!(on["link"]["autoPush"], true, "{on}");
    let main = synced(&pool, &world, kim, &kims, "four.txt").await;
    until("Kim's push", || holds(hub, "jen/first") == main).await;
    let (_, off) = choose(jen, false).await;
    assert_eq!(off["link"]["autoPush"], false);
    assert_eq!(link_of(app, *project, kim).await["autoPush"], true);

    // Connecting again as the same account keeps the choice; as another one it does not,
    // whose rights nobody lent to a Sync.
    connect(app, kim, "code-kim", "/settings/mcp").await;
    assert_eq!(link_of(app, *project, kim).await["autoPush"], true);
    connect(app, kim, "code-kimberly", "/settings/mcp").await;
    assert_eq!(link_of(app, *project, kim).await["autoPush"], false);
    let (_, on) = choose(kim, true).await;
    assert_eq!(on["link"]["autoPush"], true, "{on}");

    // Another repository starts over for everyone, also when the first comes back.
    for repository in ["jen/second", "jen/first"] {
        let (status, said) = relink(&world, repository).await;
        assert_eq!(status, StatusCode::OK, "{said}");
        let link = link_of(app, *project, kim).await;
        assert_eq!(link["autoPush"], false, "{repository}: {link}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_push_that_waited_goes_where_the_project_is_linked_by_then(pool: PgPool) {
    let (world, _) = linked(&pool).await;
    let World {
        hub,
        app,
        kim,
        project,
        ..
    } = &world;
    let push_path = format!("{}/push", code_path(&world));
    let main = main_of(&pool, *project).await;

    // Kim presses Push while Jen moves the project to the other repository.
    let gate = hub.hold("jen/second");
    let push = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let opened = async {
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
            gate.add_permits(10);
        };
        tokio::join!(call(app, "POST", &push_path, Value::Null, kim), opened).0
    };
    let ((moved, said), (pushed, answer)) = tokio::join!(relink(&world, "jen/second"), push);
    assert_eq!(moved, StatusCode::OK, "{said}");
    assert_eq!(pushed, StatusCode::OK, "{answer}");
    assert_eq!(answer["link"]["repository"], "jen/second", "{answer}");
    assert_eq!(holds(hub, "jen/first"), "");
    assert_eq!(holds(hub, "jen/second"), main);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_link_is_removed_at_once_and_stops_a_push_that_has_not_begun(pool: PgPool) {
    let (world, _) = linked(&pool).await;
    let World {
        hub,
        app,
        jen,
        kim,
        project,
        ..
    } = &world;
    let push_path = format!("{}/push", code_path(&world));
    let link_path = format!("{}/link", code_path(&world));

    let gate = hub.hold("jen/first");
    let unlink = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let within = std::time::Duration::from_secs(5);
        let gone = call(app, "DELETE", &link_path, Value::Null, jen);
        let (status, _) = tokio::time::timeout(within, gone).await.unwrap();
        assert_eq!(status, StatusCode::NO_CONTENT);
        gate.add_permits(10);
    };
    let ((status, said), ()) =
        tokio::join!(call(app, "POST", &push_path, Value::Null, kim), unlink);
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    let why = said["error"]["message"].as_str().unwrap();
    assert!(why.contains("no longer linked to jen/first"), "{why}");
    assert_eq!(holds(hub, "jen/first"), "");
    assert!(link_of(app, *project, jen).await.is_null());
}

/// Another server's change to the link, which no turn here holds back, while git sends.
#[sqlx::test(migrations = "./migrations")]
async fn a_push_never_writes_on_the_link_that_replaced_its_own(pool: PgPool) {
    use std::os::unix::fs::PermissionsExt;
    let (world, _) = linked(&pool).await;
    let World {
        hub,
        app,
        kim,
        project,
        dirs,
        ..
    } = &world;
    let push_path = format!("{}/push", code_path(&world));
    let main = main_of(&pool, *project).await;
    let (began, go) = (dirs.path().join("began"), dirs.path().join("go"));
    let hook = hub.bare("jen/first").join("hooks/pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\n",
            began.display(),
            go.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let elsewhere = async {
        until("the push", || began.exists()).await;
        sqlx::query("UPDATE project_code_links SET repo_id = 902, name = 'second', url = 'https://github.example/jen/second' WHERE project_id = $1")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        std::fs::write(&go, "").unwrap();
    };
    let ((status, said), ()) =
        tokio::join!(call(app, "POST", &push_path, Value::Null, kim), elsewhere);
    // It did happen, so it is no failure; the new link knows nothing of it.
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(holds(hub, "jen/first"), main);
    assert!(
        said["notice"].as_str().unwrap().contains("jen/first"),
        "{said}"
    );
    assert_eq!(said["link"]["repository"], "jen/second");
    assert_eq!(said["link"]["toPush"], 1, "{said}");
    assert!(said["link"]["pushedAt"].is_null(), "{said}");
}

/// A link of a development install that pushed after every Sync: from now on that is the
/// choice of the person who linked it.
#[sqlx::test(migrations = false)]
async fn an_older_links_switch_becomes_the_choice_of_who_made_it(pool: PgPool) {
    let up_to = |last: i64| {
        let mut some = sqlx::migrate!("./migrations");
        some.migrations = some
            .iter()
            .filter(|m| m.version <= last)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        some
    };
    up_to(142).run(&pool).await.unwrap();
    let (jen, kim) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(jen, "jen"), (kim, "kim")] {
        sqlx::query(
            "INSERT INTO users(id, username, display_name, role) VALUES($1, $2, $2, 'user')",
        )
        .bind(id)
        .bind(name)
        .execute(&pool)
        .await
        .unwrap();
    }
    let (on, off, nobody) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (project, linked_by, auto) in [
        (on, Some(jen), true),
        (off, Some(kim), false),
        (nobody, None, true),
    ] {
        sqlx::query("INSERT INTO projects(id, owner_id, name) VALUES($1, $2, 'Work')")
            .bind(project)
            .bind(jen)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO project_code_links(project_id, repo_id, owner, name, branch, url, auto_push, linked_by) VALUES($1, 901, 'jen', 'first', 'main', 'https://github.example/jen/first', $2, $3)")
            .bind(project)
            .bind(auto)
            .bind(linked_by)
            .execute(&pool)
            .await
            .unwrap();
    }
    up_to(143).run(&pool).await.unwrap();
    let choices: Vec<(Uuid, Uuid, i64)> =
        sqlx::query_as("SELECT project_id, owner_id, repo_id FROM project_code_push_choices")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(choices, [(on, jen, 901)]);
}
