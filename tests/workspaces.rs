//! Workspaces with and without a preview domain: without one, workspaces still run,
//! Chat says previews are off and leaves preview-like hosts alone. (The frame policy
//! is set once per process, so it isn't compared across these routers.) Previews
//! only reach a pod the Kubernetes API still reports at the address on record.
//! Requires a disposable DATABASE_URL; no cluster is contacted: a fake API server
//! answers for pods.
use axum::{
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode, Uri},
    routing::get,
    Json, Router,
};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    browser::{BrowserConfig, Browsers},
    router,
    sandbox::{SandboxConfig, Sandboxes},
    AppState,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8085";
const PASSWORD: &str = "fixture-only-password-42";
const DOMAIN: &str = "sbx.example.com";
const POD_SLUG: &str = "podslug000000001";
const SLUG: &str = "abcdefghijklmnop";

/// The Kubernetes client is configured from the environment when Sandboxes is built.
static KUBE_ENV: Mutex<()> = Mutex::new(());

/// A Kubernetes API that knows only the pods a test gives it, and notes each request.
#[derive(Default)]
struct FakeKube {
    pods: Mutex<Vec<Value>>,
    /// Volume claims the cluster holds, by the slug on their obleth.io/pod label.
    volumes: Mutex<Vec<String>>,
    /// Browser profile claims the cluster holds, by the slug on their obleth.io/browser label.
    browser_volumes: Mutex<Vec<String>>,
    seen: Mutex<Vec<String>>,
    /// A statement run once while the cluster lists pods, as a person acting meanwhile.
    on_list: Mutex<Option<(PgPool, String)>>,
    /// Answers 500 to everything, as an API server that is down.
    down: std::sync::atomic::AtomicBool,
    /// Where commands run in the pod, on this machine: its /workspace and /tmp are
    /// folders in here. Without one, the pod takes no commands.
    home: Mutex<Option<PathBuf>>,
}

impl FakeKube {
    fn set_pod(&self, ip: Option<&str>) {
        *self.pods.lock().unwrap() = ip
            .map(|ip| {
                json!({
                    "metadata": {"name": format!("sbx-{POD_SLUG}"), "labels": {
                        "app.kubernetes.io/managed-by": "obleth-chat",
                        "app.kubernetes.io/name": "obleth-sandbox",
                        "obleth.io/pod": POD_SLUG,
                    }},
                    "status": {"phase": "Running", "podIP": ip, "containerStatuses": [{"ready": true}]},
                })
            })
            .into_iter()
            .collect();
    }
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
    fn set_volumes(&self, slugs: &[&str]) {
        *self.volumes.lock().unwrap() = slugs.iter().map(|s| (*s).to_owned()).collect();
    }
    fn volumes(&self) -> Vec<String> {
        self.volumes.lock().unwrap().clone()
    }
}

struct TlsListener {
    tcp: tokio::net::TcpListener,
    tls: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((stream, address)) = self.tcp.accept().await else {
                continue;
            };
            if let Ok(stream) = self.tls.accept(stream).await {
                return (stream, address);
            }
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// Serves `kube` over TLS on a local port; returns its URL and CA file.
async fn serve_kube(kube: Arc<FakeKube>) -> (String, PathBuf) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &ca, &ca_key)
        .unwrap();
    let ca_file = std::env::temp_dir().join(format!("obleth-fake-kube-{}.pem", Uuid::new_v4()));
    std::fs::write(&ca_file, ca.pem()).unwrap();
    // Deprecated for its lack of post-quantum key exchange only.
    #[allow(deprecated)]
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let routes = Router::new()
        .route(
            "/api/v1/namespaces/nowhere/pods/{name}",
            get(
                |State(kube): State<Arc<FakeKube>>, Path(name): Path<String>| async move {
                    let pod = kube
                        .pods
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|p| p["metadata"]["name"] == name.as_str())
                        .cloned();
                    match pod {
                        Some(pod) => (StatusCode::OK, Json(pod)),
                        None => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                    }
                },
            )
            .delete(
                |State(kube): State<Arc<FakeKube>>, Path(name): Path<String>| async move {
                    let mut pods = kube.pods.lock().unwrap();
                    let before = pods.len();
                    pods.retain(|p| p["metadata"]["name"] != name.as_str());
                    if pods.len() < before {
                        (StatusCode::OK, Json(json!({})))
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                    }
                },
            ),
        )
        .route("/api/v1/namespaces/nowhere/pods/{name}/exec", get(fake_exec))
        .route(
            "/api/v1/namespaces/nowhere/pods",
            get(|State(kube): State<Arc<FakeKube>>| async move {
                let meanwhile = kube.on_list.lock().unwrap().take();
                if let Some((pool, statement)) = meanwhile {
                    sqlx::query(sqlx::AssertSqlSafe(statement)).execute(&pool).await.unwrap();
                }
                Json(json!({"items": *kube.pods.lock().unwrap()}))
            }),
        )
        .route(
            "/api/v1/namespaces/nowhere/persistentvolumeclaims",
            get(|State(kube): State<Arc<FakeKube>>| async move {
                let mut items: Vec<Value> = kube
                    .volumes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|slug| {
                        json!({"metadata": {"name": format!("sbx-{slug}"), "labels": {
                            "app.kubernetes.io/managed-by": "obleth-chat",
                            "app.kubernetes.io/name": "obleth-sandbox",
                            "obleth.io/pod": slug,
                        }}})
                    })
                    .collect();
                items.extend(kube.browser_volumes.lock().unwrap().iter().map(|slug| {
                    json!({"metadata": {"name": format!("brw-{slug}"), "labels": {
                        "app.kubernetes.io/managed-by": "obleth-chat",
                        "app.kubernetes.io/name": "obleth-sandbox",
                        "obleth.io/browser": slug,
                    }}})
                }));
                Json(json!({"items": items}))
            }),
        )
        .route(
            "/api/v1/namespaces/nowhere/persistentvolumeclaims/{name}",
            get(|Path(name): Path<String>| async move {
                Json(json!({"metadata": {"name": name}}))
            })
            .delete(
                |State(kube): State<Arc<FakeKube>>, Path(name): Path<String>| async move {
                    kube.volumes
                        .lock()
                        .unwrap()
                        .retain(|slug| format!("sbx-{slug}") != name);
                    kube.browser_volumes
                        .lock()
                        .unwrap()
                        .retain(|slug| format!("brw-{slug}") != name);
                    Json(json!({}))
                },
            ),
        )
        .route(
            "/apis/metrics.k8s.io/v1beta1/namespaces/nowhere/pods",
            get(|State(kube): State<Arc<FakeKube>>| async move {
                let items: Vec<Value> = kube.pods.lock().unwrap().iter().map(|p| json!({
                    "metadata": {"name": p["metadata"]["name"]},
                    "containers": [{"name": "sandbox", "usage": {"cpu": "250000000n", "memory": "64Mi"}}],
                })).collect();
                Json(json!({"items": items}))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            kube.clone(),
            |State(kube): State<Arc<FakeKube>>,
             request: Request<Body>,
             next: axum::middleware::Next| async move {
                kube.seen.lock().unwrap().push(format!(
                    "{} {}",
                    request.method(),
                    request.uri().path()
                ));
                if kube.down.load(std::sync::atomic::Ordering::SeqCst) {
                    return axum::response::IntoResponse::into_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                    );
                }
                next.run(request).await
            },
        ))
        .with_state(kube);
    let listener = TlsListener {
        tcp: listener,
        tls: tokio_rustls::TlsAcceptor::from(Arc::new(tls)),
    };
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (format!("https://{address}"), ca_file)
}

/// The pod's exec: runs the command here, with the pod's folders under `home`, over
/// the cluster's channel protocol.
async fn fake_exec(
    State(kube): State<Arc<FakeKube>>,
    uri: Uri,
    upgrade: axum::extract::ws::WebSocketUpgrade,
) -> axum::response::Response {
    use axum::{extract::ws::Message, response::IntoResponse};
    let Some(home) = kube.home.lock().unwrap().clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let at = home.display().to_string();
    let argv: Vec<String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .filter(|(name, _)| name == "command")
        .map(|(_, arg)| {
            // In this order: `at` is under /tmp itself.
            arg.replace("cd /tmp", &format!("cd {at}/tmp"))
                .replace("/tmp/obleth-", &format!("{at}/tmp/obleth-"))
                .replace("/workspace", &format!("{at}/workspace"))
        })
        .collect();
    upgrade
        .protocols(["v5.channel.k8s.io"])
        .on_upgrade(move |mut socket| async move {
            let output = tokio::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .output()
                .await
                .unwrap();
            let status = match output.status.code() {
                Some(0) => json!({"status":"Success"}),
                code => json!({"status":"Failure","reason":"NonZeroExitCode","details":{"causes":[
                    {"reason":"ExitCode","message":code.unwrap_or(1).to_string()}]}}),
            };
            for (channel, data) in [
                (1u8, output.stdout),
                (2, output.stderr),
                (3, status.to_string().into_bytes()),
            ] {
                let frame = [&[channel][..], &data].concat();
                let _ = socket.send(Message::Binary(frame.into())).await;
            }
            let _ = socket.send(Message::Close(None)).await;
        })
}

async fn app(pool: PgPool, preview_domain: Option<&str>) -> Router {
    app_with(pool, preview_domain, None).await.0
}

async fn app_with(
    pool: PgPool,
    preview_domain: Option<&str>,
    kube: Option<Arc<FakeKube>>,
) -> (Router, Sandboxes) {
    app_retaining(pool, preview_domain, kube, None).await
}

/// `retention` is how long after its last use a volume is deleted: none, as Chat runs
/// unless an administrator sets OBLETH_CHAT_SANDBOX_RETENTION_MINUTES.
async fn app_retaining(
    pool: PgPool,
    preview_domain: Option<&str>,
    kube: Option<Arc<FakeKube>>,
    retention: Option<Duration>,
) -> (Router, Sandboxes) {
    // Without a fake API server the Kubernetes client points nowhere, so nothing
    // here starts a pod.
    let (api, ca) = match kube {
        Some(kube) => serve_kube(kube).await,
        None => {
            let ca = std::env::temp_dir().join("obleth-workspaces-test-ca.pem");
            std::fs::write(&ca, "").unwrap();
            ("https://127.0.0.1:9".to_owned(), ca)
        }
    };
    let token = std::env::temp_dir().join("obleth-workspaces-test-token");
    std::fs::write(&token, "fixture-kube-token").unwrap();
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
    let config = sandbox_config(preview_domain, retention);
    let sandboxes = {
        let _env = KUBE_ENV.lock().unwrap();
        std::env::set_var("OBLETH_CHAT_KUBE_API", &api);
        std::env::set_var("OBLETH_CHAT_KUBE_CA_FILE", &ca);
        std::env::set_var("OBLETH_CHAT_KUBE_TOKEN_FILE", &token);
        Sandboxes::new(config, pool.clone()).unwrap()
    };
    let mut state = AppState::new(auth, pool, None, 4);
    state.sandboxes = Some(sandboxes.clone());
    (router(state, "branding".into()), sandboxes)
}

fn sandbox_config(preview_domain: Option<&str>, retention: Option<Duration>) -> SandboxConfig {
    SandboxConfig {
        namespace: "nowhere".into(),
        image: "example.invalid/none".into(),
        runtime_class: None,
        storage_class: None,
        storage: "1Gi".into(),
        disk_limit: 1 << 30,
        cpu_limit: "1".into(),
        memory_limit: "1Gi".into(),
        everyone: false,
        slots: 8,
        preview_domain: preview_domain.map(Into::into),
        preview_suffix: String::new(),
        preview_scheme: "http".into(),
        chat_origin: ORIGIN.into(),
        idle: Duration::from_secs(3600),
        retention,
    }
}

/// The browser half of Chat against `kube`, with the workspace `retention`.
async fn browsers(pool: PgPool, kube: Arc<FakeKube>, retention: Option<Duration>) -> Browsers {
    let (api, ca) = serve_kube(kube).await;
    let token = std::env::temp_dir().join("obleth-workspaces-test-token");
    std::fs::write(&token, "fixture-kube-token").unwrap();
    let config = BrowserConfig {
        image: "example.invalid/none".into(),
        cpu_limit: "1".into(),
        memory_limit: "1Gi".into(),
        storage: "1Gi".into(),
        idle: Duration::from_secs(900),
    };
    let _env = KUBE_ENV.lock().unwrap();
    std::env::set_var("OBLETH_CHAT_KUBE_API", &api);
    std::env::set_var("OBLETH_CHAT_KUBE_CA_FILE", &ca);
    std::env::set_var("OBLETH_CHAT_KUBE_TOKEN_FILE", &token);
    Browsers::new(config, sandbox_config(None, retention), pool).unwrap()
}

fn req(path: &str, host: &str, session: &(String, String), body: Option<Value>) -> Request<Body> {
    Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .header("host", host)
        .header("origin", ORIGIN)
        .header("cookie", &session.0)
        .header("x-csrf-token", &session.1)
        .header("content-type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap()
}

async fn login(app: &Router) -> (String, String) {
    login_as(app, "test-admin").await
}

async fn login_as(app: &Router, username: &str) -> (String, String) {
    let response = app
        .clone()
        .oneshot(req(
            "/api/auth/login",
            "localhost:8085",
            &(String::new(), String::new()),
            Some(json!({"username":username,"password":PASSWORD})),
        ))
        .await
        .unwrap();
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
    (cookie, body["csrfToken"].as_str().unwrap().to_owned())
}

async fn capabilities(app: &Router, host: &str, session: &(String, String)) -> Value {
    let response = app
        .clone()
        .oneshot(req("/api/capabilities", host, session, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{host}");
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn workspaces_run_without_a_preview_domain(pool: PgPool) {
    let app = app(pool, None).await;
    let admin = login(&app).await;
    let caps = capabilities(&app, "localhost:8085", &admin).await;
    assert_eq!(caps["features"]["workspaces"], true, "{caps}");
    assert_eq!(caps["features"]["previews"], false, "{caps}");
    // A host that looks like a preview is just Chat.
    let caps = capabilities(&app, "abcdef.sbx.example.com", &admin).await;
    assert_eq!(caps["features"]["previews"], false);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_preview_domain_turns_previews_on(pool: PgPool) {
    let app = app(pool, Some("sbx.example.com")).await;
    let admin = login(&app).await;
    let caps = capabilities(&app, "localhost:8085", &admin).await;
    assert_eq!(caps["features"]["previews"], true, "{caps}");
    // Preview hosts are answered by the preview proxy, never by Chat's routes.
    let response = app
        .clone()
        .oneshot(req(
            "/api/capabilities",
            "abcdef.sbx.example.com",
            &admin,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// A dev server standing in for whatever pod now answers at an address.
async fn serve_app() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Router::new().fallback(|| async { "answered by the pod at this address" });
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    port
}

/// The admin's conversation with a project in a pod recorded as running at 127.0.0.1.
async fn workspace(pool: &PgPool, preview_port: u16, status: &str) -> Uuid {
    let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE username='test-admin'")
        .fetch_one(pool)
        .await
        .unwrap();
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations(id,owner_id,title,model) VALUES($1,$2,'Site','m')")
        .bind(conversation)
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    let pod = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sandbox_pods(id,owner_id,slug,status,pod_ip) VALUES($1,$2,$3,$4,'127.0.0.1')",
    )
    .bind(pod)
    .bind(owner)
    .bind(POD_SLUG)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO sandboxes(id,conversation_id,owner_id,slug,pod_id,port,preview_port) VALUES($1,$2,$3,$4,$5,3000,$6)")
        .bind(Uuid::new_v4())
        .bind(conversation)
        .bind(owner)
        .bind(SLUG)
        .bind(pod)
        .bind(i32::from(preview_port))
        .execute(pool)
        .await
        .unwrap();
    conversation
}

async fn pod_record(pool: &PgPool) -> (String, Option<String>, Option<i32>) {
    sqlx::query_as("SELECT p.status,p.pod_ip,s.preview_port FROM sandbox_pods p JOIN sandboxes s ON s.pod_id=p.id")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn preview_request(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut request = Request::builder()
        .uri(uri)
        .header("host", format!("{SLUG}.{DOMAIN}"));
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request.body(Body::empty()).unwrap()
}

/// Opens the preview as Chat's page does; returns the preview cookie.
async fn enter_preview(app: &Router, session: &(String, String), conversation: Uuid) -> String {
    let response = app
        .clone()
        .oneshot(req(
            &format!("/api/conversations/{conversation}/workspace/preview"),
            "localhost:8085",
            session,
            Some(json!({})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let link: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(link["url"], format!("http://{SLUG}.{DOMAIN}/"));
    let response = app
        .clone()
        .oneshot(enter_request(&link, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["access-control-allow-origin"], ORIGIN);
    assert_eq!(
        response.headers()["access-control-allow-credentials"],
        "true"
    );
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.starts_with("obleth_preview="), "{cookie}");
    assert!(cookie.contains("Max-Age=3600"), "{cookie}");
    cookie.split(';').next().unwrap().to_owned()
}

/// Redeems a preview link's ticket, as a request from `origin`.
fn enter_request(link: &Value, origin: Option<&str>, method: &str) -> Request<Body> {
    let enter: Uri = link["enter"].as_str().unwrap().parse().unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(enter.path())
        .header("host", format!("{SLUG}.{DOMAIN}"))
        .header("content-type", "application/x-www-form-urlencoded");
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request
        .body(Body::from(format!(
            "ticket={}",
            link["ticket"].as_str().unwrap()
        )))
        .unwrap()
}

async fn text(response: axum::response::Response) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn previews_reach_only_the_pod_still_at_the_recorded_address(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    let cookie = enter_preview(&app, &admin, conversation).await;

    // The pod was replaced and its old address may belong to another pod now.
    kube.set_pod(Some("10.0.0.9"));
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(text(response).await.contains("not running"));
    assert_eq!(pod_record(&pool).await, ("stopped".into(), None, None));

    // Once the record and the pod agree again, the preview is served, and the
    // confirmation is reused for the next few seconds of requests.
    sqlx::query("UPDATE sandbox_pods SET status='running',pod_ip='127.0.0.1'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sandboxes SET preview_port=$1")
        .bind(i32::from(port))
        .execute(&pool)
        .await
        .unwrap();
    kube.set_pod(Some("127.0.0.1"));
    kube.seen.lock().unwrap().clear();
    for path in ["/", "/app.js"] {
        let response = app
            .clone()
            .oneshot(preview_request(path, Some(&cookie)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(text(response).await, "answered by the pod at this address");
    }
    assert_eq!(
        kube.seen(),
        [format!(
            "GET /api/v1/namespaces/nowhere/pods/sbx-{POD_SLUG}"
        )]
    );

    // A deleted pod is noticed the same way once the confirmation is old.
    kube.set_pod(None);
    tokio::time::sleep(Duration::from_millis(5200)).await;
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(pod_record(&pool).await, ("stopped".into(), None, None));
}

/// A page opened in Chat's frame gets the picker's script tag after it, so the
/// person can point at an element; anything the app's own code fetches, and every
/// answer that is not a whole HTML page, arrives exactly as the app sent it.
#[sqlx::test(migrations = "./migrations")]
async fn a_page_in_the_frame_gets_the_picker_and_nothing_else_changes(pool: PgPool) {
    const PAGE: &str = "<!doctype html><title>App</title><h1>Hello</h1>";
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Router::new()
        .route(
            "/",
            get(|headers: axum::http::HeaderMap| async move {
                // A page for the frame is asked for uncompressed, so the tag can
                // follow it; the app's own fetch asks as the browser did.
                let framed = headers.get("sec-fetch-dest").is_some_and(|d| d == "iframe");
                assert_eq!(headers.get("accept-encoding").is_none(), framed);
                ([("content-type", "text/html; charset=utf-8")], PAGE)
            }),
        )
        .route(
            "/data.json",
            get(|| async { ([("content-type", "application/json")], "{\"a\":1}") }),
        )
        .route(
            "/missing",
            get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    [("content-type", "text/html")],
                    "<p>none</p>",
                )
            }),
        );
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let conversation = workspace(&pool, port, "running").await;
    let cookie = enter_preview(&app, &admin, conversation).await;
    let ask = |path: &'static str, dest: Option<&'static str>| {
        let app = app.clone();
        let cookie = cookie.clone();
        async move {
            let mut request = preview_request(path, Some(&cookie));
            request
                .headers_mut()
                .insert("accept-encoding", "gzip, br".parse().unwrap());
            if let Some(dest) = dest {
                request
                    .headers_mut()
                    .insert("sec-fetch-dest", dest.parse().unwrap());
            }
            app.oneshot(request).await.unwrap()
        }
    };

    let framed = ask("/", Some("iframe")).await;
    assert_eq!(framed.status(), StatusCode::OK);
    // Longer than the app said, so its length is not passed on.
    assert!(framed.headers().get("content-length").is_none());
    let body = text(framed).await;
    // The console's script right after the doctype, before the app's own, and the
    // picker after the page.
    assert_eq!(
        body,
        "<!doctype html><script src=\"/__obleth/console.js\" data-obleth></script>\
         <title>App</title><h1>Hello</h1>\n<script src=\"/__obleth/pick.js\" defer data-obleth></script>"
    );

    // The app's own fetch of the same address, data, and an error page: untouched.
    for (path, dest, status, expect) in [
        ("/", Some("empty"), StatusCode::OK, PAGE),
        ("/", None, StatusCode::OK, PAGE),
        ("/data.json", Some("iframe"), StatusCode::OK, "{\"a\":1}"),
        (
            "/missing",
            Some("iframe"),
            StatusCode::NOT_FOUND,
            "<p>none</p>",
        ),
    ] {
        let response = ask(path, dest).await;
        assert_eq!(response.status(), status, "{path} {dest:?}");
        assert_eq!(text(response).await, expect, "{path} {dest:?}");
    }

    // The script talks to this Chat's page only, and is Chat's to serve: the app
    // is never asked for it, and it needs the preview's own sign-in.
    let script = ask("/__obleth/pick.js", Some("script")).await;
    assert_eq!(script.status(), StatusCode::OK);
    assert_eq!(
        script.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    let script = text(script).await;
    assert!(
        script.contains(&format!("const CHAT = \"{ORIGIN}\";")),
        "{script}"
    );
    assert!(!script.contains("__CHAT_ORIGIN__"));
    let console = ask("/__obleth/console.js", Some("script")).await;
    assert_eq!(console.status(), StatusCode::OK);
    let console = text(console).await;
    assert!(
        console.contains(&format!("const CHAT = \"{ORIGIN}\";")),
        "{console}"
    );
    assert!(console.contains("window.parent === window"));
    for path in ["/__obleth/pick.js", "/__obleth/console.js"] {
        let response = app
            .clone()
            .oneshot(preview_request(path, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn preview_access_ends_with_the_sign_in(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    let cookie = enter_preview(&app, &admin, conversation).await;
    // A preview left open on its own keeps the sign-in it came from in use.
    sqlx::query("UPDATE auth_sessions SET last_used_at=NOW()-interval '3 days'")
        .execute(&pool)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let noted: bool =
        sqlx::query_scalar("SELECT last_used_at > NOW()-interval '1 minute' FROM auth_sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(noted);

    let response = app
        .clone()
        .oneshot(req(
            "/api/auth/logout",
            "localhost:8085",
            &admin,
            Some(json!({})),
        ))
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    // A confirmed sign-in is trusted for a few seconds of requests.
    tokio::time::sleep(Duration::from_millis(5200)).await;
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // A new sign-in works, and disabling the account ends it as well.
    let admin = login(&app).await;
    let cookie = enter_preview(&app, &admin, conversation).await;
    sqlx::query("UPDATE users SET role='user' WHERE username='test-admin'")
        .execute(&pool)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "workspaces are for administrators here"
    );
}

/// A second account, signed in, that may not use workspaces itself.
async fn reader(app: &Router, admin: &(String, String)) -> (String, String) {
    let response = app
        .clone()
        .oneshot(req(
            "/api/admin/users",
            "localhost:8085",
            admin,
            Some(json!({"username":"reader","password":PASSWORD,"displayName":"Reader","role":"user"})),
        ))
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    login_as(app, "reader").await
}

async fn share(app: &Router, admin: &(String, String), conversation: Uuid, scope: &str) {
    let shared = share_with(app, admin, conversation, json!({"scope":scope})).await;
    assert_eq!(shared["scope"], scope);
}

/// Shares the chat with everyone signed in, and its app too.
async fn share_app(app: &Router, admin: &(String, String), conversation: Uuid) {
    let body = json!({"scope":"signed_in","preview":true});
    let shared = share_with(app, admin, conversation, body).await;
    assert_eq!(shared["previewShared"], true);
}

async fn share_with(
    app: &Router,
    admin: &(String, String),
    conversation: Uuid,
    body: Value,
) -> Value {
    let mut request = req(
        &format!("/api/conversations/{conversation}/share"),
        "localhost:8085",
        admin,
        Some(body),
    );
    *request.method_mut() = axum::http::Method::PUT;
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let answer: Value = serde_json::from_str(&text(response).await).unwrap();
    answer["share"].clone()
}

/// What a reader's shared chat offers as its preview.
async fn offered(app: &Router, session: &(String, String), conversation: Uuid) -> Value {
    let path = format!("/api/shared/{conversation}");
    let response = app
        .clone()
        .oneshot(req(&path, "localhost:8085", session, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let shared: Value = serde_json::from_str(&text(response).await).unwrap();
    shared["share"]["preview"].clone()
}

/// Opens a shared app as Chat's /preview page does; returns the reader's cookie.
async fn enter_shared(app: &Router, session: &(String, String)) -> String {
    let (status, link) = address_link(app, session, "").await;
    assert_eq!(status, StatusCode::OK, "{link}");
    let response = app
        .clone()
        .oneshot(enter_request(&link, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

async fn status_of(app: &Router, uri: &str, cookie: &str) -> StatusCode {
    app.clone()
        .oneshot(preview_request(uri, Some(cookie)))
        .await
        .unwrap()
        .status()
}

/// Asks Chat for a preview by its address, as Chat's /preview page does.
async fn address_link(
    app: &Router,
    session: &(String, String),
    search: &str,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(req(
            &format!("/api/previews/{SLUG}{search}"),
            "localhost:8085",
            session,
            Some(json!({})),
        ))
        .await
        .unwrap();
    let status = response.status();
    (
        status,
        serde_json::from_str(&text(response).await).unwrap_or(Value::Null),
    )
}

/// The preview opened in a browser tab, as a shared address is.
fn tab_request(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut request = preview_request(uri, cookie);
    request
        .headers_mut()
        .insert("sec-fetch-dest", "document".parse().unwrap());
    request
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_app_opens_for_readers_until_it_is_unshared(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;

    // Not shared: the reader gets nothing, and the answer does not say the preview exists.
    let (status, body) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.to_string().contains("not shared with you"), "{body}");

    // Sharing the chat alone does not share its app.
    share(&app, &admin, conversation, "signed_in").await;
    assert_eq!(offered(&app, &reader, conversation).await, Value::Null);
    let (status, _) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    share_app(&app, &admin, conversation).await;
    assert_eq!(
        offered(&app, &reader, conversation).await,
        format!("/preview/{SLUG}")
    );

    // A reader needs no workspace of their own; the page and query come back.
    let (status, link) = address_link(&app, &reader, "?path=%2Fmissions&query=fly%3Dfree").await;
    assert_eq!(status, StatusCode::OK, "{link}");
    assert_eq!(link["running"], true);
    assert_eq!(
        link["url"],
        format!("http://{SLUG}.{DOMAIN}/missions?fly=free")
    );
    let response = app
        .clone()
        .oneshot(enter_request(&link, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, "answered by the pod at this address");

    // The address alone, opened in a tab, goes through Chat and back to the same page;
    // a frame or a script's request gets the reason instead.
    let response = app
        .clone()
        .oneshot(tab_request("/missions?fly=free", None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()["location"],
        format!("{ORIGIN}/preview/{SLUG}?path=%2Fmissions&query=fly%3Dfree").as_str()
    );
    let response = app
        .clone()
        .oneshot(preview_request("/missions", None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Unsharing ends the reader's access on their next request, cookie or not.
    share(&app, &admin, conversation, "none").await;
    let response = app
        .clone()
        .oneshot(tab_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(text(response).await.contains("not shared with you"));
    let (status, _) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The owner keeps theirs.
    let cookie = enter_preview(&app, &admin, conversation).await;
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn sharing_the_app_covers_only_the_people_it_was_turned_on_for(pool: PgPool) {
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), None).await;
    let admin = login(&app).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    share_app(&app, &admin, conversation).await;
    // Saved again for the same people, it stays on; stopped and shared again, it is off.
    let same = share_with(&app, &admin, conversation, json!({"scope":"signed_in"})).await;
    assert_eq!(same["previewShared"], true);
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO user_groups(id,name) VALUES($1,'Lab')")
        .bind(group)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_group_members(group_id,user_id) SELECT $1,id FROM users")
        .bind(group)
        .execute(&pool)
        .await
        .unwrap();
    let body = json!({"scope":"group","groupId":group});
    let other = share_with(&app, &admin, conversation, body).await;
    assert_eq!(other["previewShared"], false);
    let none = json!({"scope":"none","preview":true});
    let none = share_with(&app, &admin, conversation, none).await;
    assert_eq!(none["previewShared"], false);
}

/// A server that answers one path as a tool does and every other as an app may.
async fn serve_answer(path: &'static str, answer: &'static str) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Router::new().fallback(move |uri: Uri| async move {
        if uri.path() == path {
            answer
        } else {
            "<!doctype html><title>An app that answers every path</title>"
        }
    });
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    port
}

/// An app that answers with the path and cookies it was sent, sets a cookie at /set,
/// and at /api/kernelspecs answers as an open Jupyter server does when `jupyter`.
async fn serve_telling_app(jupyter: Arc<std::sync::atomic::AtomicBool>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Router::new()
        .route(
            "/set",
            get(|| async { ([("set-cookie", "app=a=1; Path=/; Max-Age=600")], "set") }),
        )
        .route(
            "/api/kernelspecs",
            get(move || {
                let open = jupyter.load(std::sync::atomic::Ordering::SeqCst);
                async move {
                    if open {
                        Ok(Json(json!({"default":"python3","kernelspecs":{}})))
                    } else {
                        Err(StatusCode::NOT_FOUND)
                    }
                }
            }),
        )
        .fallback(|request: Request<Body>| async move {
            let header = |name: &str| {
                request
                    .headers()
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_owned()
            };
            format!(
                "{} cookies {} email {}",
                request.uri().path(),
                header("cookie"),
                header("x-forwarded-email")
            )
        });
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    port
}

#[sqlx::test(migrations = "./migrations")]
async fn readers_of_a_shared_app_get_no_private_files(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    share_app(&app, &admin, conversation).await;
    // One attachment on the path the chat shows, one on a version edited away.
    let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE username='test-admin'")
        .fetch_one(&pool)
        .await
        .unwrap();
    for (ordinal, name) in [(0, "shown plot.png"), (1, "hidden.csv")] {
        let (message, file) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,ordinal,status) VALUES($1,$2,'user','x',$3,'completed')")
            .bind(message).bind(conversation).bind(ordinal).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO attachments(id,owner_id,name,mime_type,kind,size,data) VALUES($1,$2,$3,'text/plain','text',1,'x'::bytea)")
            .bind(file).bind(owner).bind(name).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO message_attachments(message_id,attachment_id,position) VALUES($1,$2,0)",
        )
        .bind(message)
        .bind(file)
        .execute(&pool)
        .await
        .unwrap();
        if ordinal == 0 {
            sqlx::query("UPDATE conversations SET selected_leaf_id=$2 WHERE id=$1")
                .bind(conversation)
                .bind(message)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    let cookie = enter_shared(&app, &reader).await;
    for open in [
        "/",
        "/src/main.js",
        "/uploads/shown%20plot.png",
        "/static/uploads/logo.png",
        // With a base path the project's own folder is served below it.
        "/my-repo/uploads/shown%20plot.png",
        "/api/uploads/x",
        "/node_modules/.vite/deps/react.js",
    ] {
        assert_eq!(
            status_of(&app, open, &cookie).await,
            StatusCode::OK,
            "{open}"
        );
    }
    let fs = format!("/@fs/workspace/{SLUG}/uploads/hidden.csv");
    let private = [
        "/uploads/",
        "/uploads",
        "//uploads/hidden.csv",
        "/./uploads/hidden.csv",
        "/%75ploads/hidden.csv",
        "/uploads%2Fhidden.csv",
        "/src/%2e%2e/uploads/hidden.csv",
        "/uploads/notes.txt",
        "/my-repo/uploads/hidden.csv",
        "/a/b/%75ploads/hidden.csv/",
        "/.env",
        "/%2Eenv.local",
        "/.git/HEAD",
        "/sub/.git/config",
        fs.as_str(),
    ];
    for path in private {
        assert_eq!(
            status_of(&app, path, &cookie).await,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    // The owner's own preview is served as it was.
    let cookie = enter_preview(&app, &admin, conversation).await;
    assert_eq!(
        status_of(&app, "/uploads/hidden.csv", &cookie).await,
        StatusCode::OK
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_app_receives_only_the_cookies_it_set(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let port = serve_telling_app(Default::default()).await;
    let conversation = workspace(&pool, port, "running").await;
    share_app(&app, &admin, conversation).await;
    let view = enter_shared(&app, &reader).await;
    let response = app
        .clone()
        .oneshot(preview_request("/set", Some(&view)))
        .await
        .unwrap();
    let set: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned())
        .collect();
    assert_eq!(set.len(), 2, "the app's cookie and what vouches for it");
    assert_eq!(set[0], "app=a=1");
    let ask = |cookies: String| {
        let app = app.clone();
        async move {
            let mut request = preview_request("/whoami", Some(&cookies));
            request
                .headers_mut()
                .insert("x-forwarded-email", "reader@example.com".parse().unwrap());
            text(app.oneshot(request).await.unwrap()).await
        }
    };
    // A sign-in for the whole organisation stays out, also under the app's cookie name.
    let all = format!("{view}; sso=secret; app=other-sites; {}", set.join("; "));
    assert_eq!(ask(all).await, "/whoami cookies app=a=1 email -");
    assert_eq!(
        ask(format!("{view}; sso=secret")).await,
        "/whoami cookies - email -"
    );
    // The owner's own app gets every cookie, as before, without Chat's.
    let view = enter_preview(&app, &admin, conversation).await;
    assert_eq!(
        ask(format!("{view}; theme=dark")).await,
        "/whoami cookies theme=dark email -"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_server_that_runs_code_opens_for_its_owner_only(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let jupyter = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let port = serve_telling_app(jupyter.clone()).await;
    let conversation = workspace(&pool, port, "running").await;
    share_app(&app, &admin, conversation).await;
    let cookie = enter_shared(&app, &reader).await;
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::OK);

    // The next reader finds a notebook server there: nobody but the owner opens it,
    // the earlier reader's cookie included.
    jupyter.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, _) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::NOT_FOUND);
    assert_eq!(offered(&app, &reader, conversation).await, Value::Null);
    let cookie = enter_preview(&app, &admin, conversation).await;
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::OK);
}

/// Started from a script, a tool is known by its answers, whichever it is.
#[sqlx::test(migrations = "./migrations")]
async fn other_tools_that_run_code_are_found_by_their_answers(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let conversation = workspace(&pool, 3000, "running").await;
    share_app(&app, &admin, conversation).await;
    for (path, answer, opens) in [
        ("/token", r#"{"token": ""}"#, false),
        ("/healthz", r#"{"status":"alive","lastHeartbeat":1}"#, false),
        ("/settings", r#"{"httpNodeRoot":"/"}"#, false),
        ("/healthz", r#"{"status":"ok"}"#, true),
        ("/token", r#"{"token":"abc"}"#, true),
    ] {
        let port = serve_answer(path, answer).await;
        sqlx::query("UPDATE sandboxes SET preview_port=$1,owner_only=FALSE")
            .bind(i32::from(port))
            .execute(&pool)
            .await
            .unwrap();
        let (status, link) = address_link(&app, &reader, "").await;
        let expected = if opens {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(status, expected, "{path} {answer}: {link}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_preview_wakes_its_asleep_workspace(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    share_app(&app, &admin, conversation).await;
    let (status, link) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::OK, "{link}");
    assert_eq!(link["running"], false);
    // Chat starts the owner's pod in the background.
    let mut asked = false;
    for _ in 0..50 {
        if !kube.seen().is_empty() {
            asked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(asked, "the workspace was not woken");
    // Meanwhile a tab on the address goes to Chat's page, which waits for it.
    let response = app
        .clone()
        .oneshot(enter_request(&link, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let response = app
        .clone()
        .oneshot(tab_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()["location"],
        format!("{ORIGIN}/preview/{SLUG}").as_str()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn reconciling_stops_records_whose_pod_is_gone(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    workspace(&pool, 3000, "running").await;
    let stop = CancellationToken::new();
    let worker = tokio::spawn(sandboxes.worker(stop.clone()));
    let mut record = pod_record(&pool).await;
    for _ in 0..50 {
        if record.0 == "stopped" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        record = pod_record(&pool).await;
    }
    stop.cancel();
    worker.await.unwrap();
    assert_eq!(record, ("stopped".into(), None, None), "{:?}", kube.seen());
}

#[sqlx::test(migrations = "./migrations")]
async fn stopping_an_idle_pod_does_not_wait_on_its_own_pass(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    workspace(&pool, 3000, "running").await;
    // Idle past the hour allowed: the pass deletes the pod, then finds it gone.
    for table in ["sandbox_pods", "sandboxes"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET last_used_at=NOW()-interval '2 hours'"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let stop = CancellationToken::new();
    let worker = tokio::spawn(sandboxes.worker(stop.clone()));
    let mut record = pod_record(&pool).await;
    for _ in 0..50 {
        if record.0 == "stopped" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        record = pod_record(&pool).await;
    }
    stop.cancel();
    let finished = tokio::time::timeout(Duration::from_secs(10), worker).await;
    assert_eq!(record, ("stopped".into(), None, None), "{:?}", kube.seen());
    assert!(
        finished.is_ok(),
        "the pass never finished: {:?}",
        kube.seen()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn downloading_never_wakes_a_workspace(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    let response = app
        .clone()
        .oneshot(req(
            &format!("/api/conversations/{conversation}/workspace/download"),
            "localhost:8085",
            &admin,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(text(response).await.contains("Open it first"));
    assert_eq!(kube.seen(), Vec::<String>::new());
    assert_eq!(pod_record(&pool).await.0, "stopped");
}

#[sqlx::test(migrations = "./migrations")]
async fn research_runs_stop_when_workspace_access_ends(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (project, research, experiment, run) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Study')")
        .bind(project)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO research(id,project_id,owner_id,conversation_id,goal,metric,direction,run_command) VALUES($1,$2,$3,$4,'Faster','loss','min','python train.py')")
        .bind(research).bind(project).bind(owner).bind(conversation)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch) VALUES($1,$2,'Baseline','exp/baseline')")
        .bind(experiment).bind(research)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status) VALUES($1,$2,$3,1,'abc123','running')")
        .bind(run).bind(research).bind(experiment)
        .execute(&pool).await.unwrap();

    sqlx::query("UPDATE users SET enabled=FALSE WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!obleth_chat::research::check(&pool, &sandboxes, run).await);
    let (status, log): (String, String) =
        sqlx::query_as("SELECT status,log_tail FROM research_runs WHERE id=$1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "lost");
    assert!(log.contains("no longer use workspaces"), "{log}");
}

#[sqlx::test(migrations = "./migrations")]
async fn only_chats_own_page_can_redeem_a_preview_ticket(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    let response = app
        .clone()
        .oneshot(req(
            &format!("/api/conversations/{conversation}/workspace/preview"),
            "localhost:8085",
            &admin,
            Some(json!({})),
        ))
        .await
        .unwrap();
    let link: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    // A ticket sent to someone else as a link, or posted to the preview by any page
    // but Chat's (another site, another workspace's preview, a page with its origin
    // hidden), opens nothing.
    let lure = format!(
        "/__obleth/enter?ticket={}",
        link["ticket"].as_str().unwrap()
    );
    let response = app
        .clone()
        .oneshot(preview_request(&lure, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(response.headers().get("set-cookie").is_none());
    for (origin, method) in [
        (None, "POST"),
        (Some("https://elsewhere.example"), "POST"),
        (Some("http://bbcdefghijklmnop.sbx.example.com"), "POST"),
        (Some("null"), "POST"),
        (Some(ORIGIN), "GET"),
    ] {
        let response = app
            .clone()
            .oneshot(enter_request(&link, origin, method))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{origin:?} {method}"
        );
        assert!(response.headers().get("set-cookie").is_none(), "{origin:?}");
        assert!(response
            .headers()
            .get("access-control-allow-origin")
            .is_none());
    }
    // Chat's page can, and a forged ticket is refused there too.
    let response = app
        .clone()
        .oneshot(enter_request(&link, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut forged = link.clone();
    forged["ticket"] = json!("e30.AAAA");
    let response = app
        .clone()
        .oneshot(enter_request(&forged, Some(ORIGIN), "POST"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.headers()["access-control-allow-origin"], ORIGIN);
    assert!(text(response).await.contains("expired"));
}

#[sqlx::test(migrations = "./migrations")]
async fn other_pages_cannot_send_changes_into_a_preview(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    let cookie = enter_preview(&app, &admin, conversation).await;
    let post = |headers: &[(&str, &str)]| {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/save")
            .header("host", format!("{SLUG}.{DOMAIN}"))
            .header("cookie", &cookie);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.body(Body::from("x=1")).unwrap()
    };
    let own = format!("http://{SLUG}.{DOMAIN}");
    // Another workspace's preview is the same site, so the browser sends the cookie.
    for refused in [
        vec![("sec-fetch-site", "same-site")],
        vec![("sec-fetch-site", "cross-site"), ("origin", own.as_str())],
        vec![("origin", "http://bbcdefghijklmnop.sbx.example.com")],
    ] {
        let response = app.clone().oneshot(post(&refused)).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{refused:?}");
    }
    for allowed in [
        vec![("sec-fetch-site", "same-origin"), ("origin", own.as_str())],
        vec![("origin", own.as_str())],
    ] {
        let response = app.clone().oneshot(post(&allowed)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{allowed:?}");
        assert_eq!(text(response).await, "answered by the pod at this address");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_page_load_checks_the_pod_once_and_rides_out_an_api_outage(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let port = serve_app().await;
    let conversation = workspace(&pool, port, "running").await;
    let cookie = enter_preview(&app, &admin, conversation).await;
    // Many assets at once share one check of the pod.
    kube.seen.lock().unwrap().clear();
    let loads = (0..40).map(|index| {
        let app = app.clone();
        let cookie = cookie.clone();
        async move {
            app.oneshot(preview_request(
                &format!("/asset-{index}.js"),
                Some(&cookie),
            ))
            .await
            .unwrap()
            .status()
        }
    });
    let statuses = futures_util::future::join_all(loads).await;
    assert!(
        statuses.iter().all(|s| *s == StatusCode::OK),
        "{statuses:?}"
    );
    assert_eq!(kube.seen().len(), 1, "{:?}", kube.seen());
    // While the API server is down, a recent confirmation still serves the preview.
    kube.down.store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(5200)).await;
    let response = app
        .clone()
        .oneshot(preview_request("/", Some(&cookie)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(pod_record(&pool).await.0, "running");
}

/// A verdicts endpoint that keeps each request and answers `yes` for every question.
async fn verdicts_endpoint(yes: f64) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mock = Router::new()
        .route(
            "/v1/verdicts",
            axum::routing::post(
                move |State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    let verdicts: serde_json::Map<String, Value> = body["questions"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(id, _)| (id.clone(), json!({"type": "boolean", "value": yes >= 0.5, "probabilities": {"true": yes, "false": 1.0 - yes}, "confidence": 0.7})))
                        .collect();
                    seen.lock().unwrap().push(body);
                    Json(json!({"model": "judge-31b", "verdicts": verdicts, "usage": {"prompt_tokens": 900, "completion_tokens": 1, "total_tokens": 901}}))
                },
            ),
        )
        .with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    (format!("http://{address}"), seen)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_finished_run_is_checked_for_whether_it_tested_its_idea(pool: PgPool) {
    use obleth_chat::{
        auth::{Identity, Role},
        decisions::{Asker, Decisions},
        research::tools::{run, Ctx},
    };
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let sandbox = sandboxes.get(owner, conversation).await.unwrap().unwrap();
    let (project, research, baseline, child) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Study')")
        .bind(project)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO research(id,project_id,owner_id,conversation_id,goal,metric,direction,run_command) VALUES($1,$2,$3,$4,'Lower loss','loss','min','python train.py')")
        .bind(research).bind(project).bind(owner).bind(conversation)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch,frozen) VALUES($1,$2,'Baseline','research/baseline',TRUE)")
        .bind(baseline).bind(research)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,parent_id,title,description,branch,frozen) VALUES($1,$2,$3,'Higher learning rate','Raise lr from 3e-4 to 1e-3','research/lr-1e3',TRUE)")
        .bind(child).bind(research).bind(baseline)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,reported,finished_at) VALUES($1,$2,$3,1,'aaa','completed',2.5,TRUE,NOW())")
        .bind(Uuid::new_v4()).bind(research).bind(baseline)
        .execute(&pool).await.unwrap();
    let identity = Identity {
        id: owner,
        username: "test-admin".into(),
        display_name: "Test admin".into(),
        role: Role::Admin,
        session: None,
    };
    let decisions = Decisions::new(pool.clone(), None);
    let ctx = Ctx {
        pool: &pool,
        sb: &sandboxes,
        sandbox: &sandbox,
        user: owner,
        conversation,
        project,
        ask: Some(Asker {
            decisions: &decisions,
            gateway: None,
            user: &identity,
        }),
    };
    let mut number = 1;
    let mut finish = |diff: &'static str| {
        number += 1;
        let (id, number) = (Uuid::new_v4(), number);
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,metrics,log_tail,diff,finished_at) VALUES($1,$2,$3,$4,'bbb','completed',2.4,'{\"loss\":2.4}','config: lr=0.0003\nloss=2.4\n',$5,NOW())")
                .bind(id).bind(research).bind(child).bind(number).bind(diff)
                .execute(&pool).await.unwrap();
            id
        }
    };
    let decision = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<Value>>("SELECT decision FROM research_runs WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    const DIFF: &str = "-lr = 3e-4\n+lr = 1e-3\n";
    let set = |endpoint: &str, url: Option<&str>, check_runs: bool| {
        let pool = pool.clone();
        let (endpoint, url) = (endpoint.to_owned(), url.map(str::to_owned));
        async move {
            sqlx::query("UPDATE decisions SET endpoint=$1, url=$2, check_runs=$3")
                .bind(endpoint)
                .bind(url)
                .bind(check_runs)
                .execute(&pool)
                .await
                .unwrap();
        }
    };

    // The output still shows the old learning rate: the check doubts the run, the
    // model is told to read before trusting it, and the node stays frozen.
    let (url, seen) = verdicts_endpoint(0.1).await;
    set("custom", Some(&format!("{url}/v1/verdicts")), true).await;
    let doubted = finish(DIFF).await;
    let out = run(&ctx, "experiment_wait", "{}").await;
    assert!(out.summary.contains("check doubts it"), "{}", out.summary);
    assert!(out.output.contains("A check by judge-31b doubts this run tested its idea: it gives 10% that it did. Before trusting loss=2.4"), "{}", out.output);
    let found = decision(doubted).await.unwrap();
    assert_eq!(found["model"], "judge-31b");
    assert_eq!(found["tested"], 0.1);
    let asked = seen.lock().unwrap()[0].clone();
    assert_eq!(asked["state"]["idea"]["title"], "Higher learning rate");
    assert_eq!(
        asked["state"]["idea"]["description"],
        "Raise lr from 3e-4 to 1e-3"
    );
    assert_eq!(asked["state"]["change_from_parent"], DIFF);
    assert!(asked["state"]["output"]
        .as_str()
        .unwrap()
        .contains("lr=0.0003"));
    assert_eq!(asked["questions"]["tested"]["type"], "boolean");
    assert_eq!(asked["on_no_answer"], "low_confidence");
    assert!(asked.get("model").is_none());

    // A run the check believes is reported as before.
    let (url, _) = verdicts_endpoint(0.9).await;
    set("custom", Some(&format!("{url}/v1/verdicts")), true).await;
    let trusted = finish(DIFF).await;
    let out = run(&ctx, "experiment_wait", "{}").await;
    assert!(!out.output.contains("doubts"), "{}", out.output);
    assert_eq!(decision(trusted).await.unwrap()["tested"], 0.9);

    // A run with its parent's code has nothing to check.
    let unchanged = finish("").await;
    run(&ctx, "experiment_wait", "{}").await;
    assert_eq!(decision(unchanged).await, None);

    // With no answer the result is reported without a check, and the run says why.
    set("gateway", None, true).await;
    let skipped = finish(DIFF).await;
    let out = run(&ctx, "experiment_wait", "{}").await;
    assert!(
        out.output.contains("The node is now frozen."),
        "{}",
        out.output
    );
    assert_eq!(
        decision(skipped).await.unwrap(),
        json!({"skipped": "Chat has no gateway to ask"})
    );

    // Turned off, nothing is asked or recorded.
    set("custom", Some(&format!("{url}/v1/verdicts")), false).await;
    let unchecked = finish(DIFF).await;
    run(&ctx, "experiment_wait", "{}").await;
    assert_eq!(decision(unchecked).await, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn new_experiments_say_what_they_build_on_and_a_doubted_placement_is_refused_once(
    pool: PgPool,
) {
    use obleth_chat::{
        auth::{Identity, Role},
        decisions::{Asker, Decisions},
        research::tools::{run, Ctx},
    };
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let sandbox = sandboxes.get(owner, conversation).await.unwrap().unwrap();
    let (project, research, baseline, warmup) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Study')")
        .bind(project)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO research(id,project_id,owner_id,conversation_id,goal,metric,direction,run_command) VALUES($1,$2,$3,$4,'Lower loss','loss','min','python train.py')")
        .bind(research).bind(project).bind(owner).bind(conversation)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch,frozen) VALUES($1,$2,'Baseline','research/baseline',TRUE)")
        .bind(baseline).bind(research)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,parent_id,title,description,branch,frozen) VALUES($1,$2,$3,'Warmup 500 steps','Add a 500-step linear warmup','research/warmup-500',TRUE)")
        .bind(warmup).bind(research).bind(baseline)
        .execute(&pool).await.unwrap();
    for (number, node, loss) in [(1, baseline, 2.5), (2, warmup, 2.3)] {
        sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,reported,finished_at) VALUES($1,$2,$3,$4,'aaa','completed',$5,TRUE,NOW())")
            .bind(Uuid::new_v4()).bind(research).bind(node).bind(number).bind(loss)
            .execute(&pool).await.unwrap();
    }
    let identity = Identity {
        id: owner,
        username: "test-admin".into(),
        display_name: "Test admin".into(),
        role: Role::Admin,
        session: None,
    };
    let decisions = Decisions::new(pool.clone(), None);
    let ctx = Ctx {
        pool: &pool,
        sb: &sandboxes,
        sandbox: &sandbox,
        user: owner,
        conversation,
        project,
        ask: Some(Asker {
            decisions: &decisions,
            gateway: None,
            user: &identity,
        }),
    };
    let set = |url: String, check_tree: bool| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE decisions SET endpoint='custom', url=$1, check_tree=$2")
                .bind(url)
                .bind(check_tree)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    let short = &warmup.simple().to_string()[..8];

    // A child of a measured node has to say what it keeps from it.
    let out = run(
        &ctx,
        "experiment_create",
        &json!({"parent": short, "title": "Cosine decay"}).to_string(),
    )
    .await;
    assert!(!out.ok);
    assert!(
        out.output
            .contains("Say in builds_on what “Warmup 500 steps” established"),
        "{}",
        out.output
    );
    assert!(
        out.output
            .contains("make it a child of “Baseline” [baseline]"),
        "{}",
        out.output
    );

    // An alternative to the parent, filed under it, is refused once with where it belongs.
    let (url, seen) = verdicts_endpoint(0.2).await;
    set(format!("{url}/v1/verdicts"), true).await;
    let args = json!({"parent": short, "title": "Warmup 2000 steps", "description": "A 2000-step warmup instead of 500", "builds_on": "the warmup"});
    let out = run(&ctx, "experiment_create", &args.to_string()).await;
    assert!(!out.ok);
    assert_eq!(out.summary, "Placement doubted");
    assert!(out.output.contains("A check by judge-31b doubts “Warmup 2000 steps” builds on “Warmup 500 steps”: it gives 20% that it fits."), "{}", out.output);
    assert!(
        out.output
            .contains("as a child of “Baseline” [baseline]. Nothing was created."),
        "{}",
        out.output
    );
    assert!(out.output.contains("confirm: true"), "{}", out.output);
    let asked = seen.lock().unwrap()[0].clone();
    assert_eq!(asked["state"]["parent"]["title"], "Warmup 500 steps");
    assert_eq!(asked["state"]["parent"]["result"], "loss=2.3 (run 2)");
    assert_eq!(asked["state"]["new_experiment"]["builds_on"], "the warmup");
    assert_eq!(asked["questions"]["fits"]["type"], "boolean");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM experiments")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);

    // Confirmed, it goes on to make the branch (which this test has no pod for).
    let mut confirmed = args.clone();
    confirmed["confirm"] = json!(true);
    let out = run(&ctx, "experiment_create", &confirmed.to_string()).await;
    assert_ne!(out.summary, "Placement doubted");

    // Under the baseline, once a round has a winner, a new decision is pointed to the winner.
    let out = run(
        &ctx,
        "experiment_create",
        &json!({"parent": "baseline", "title": "Bigger batch"}).to_string(),
    )
    .await;
    assert!(
        out.output.contains("“Warmup 500 steps” ["),
        "{}",
        out.output
    );
    assert!(
        out.output
            .contains("has the best result so far (run 2: 2.3)"),
        "{}",
        out.output
    );
    let asked = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        asked["state"]["round_under_baseline"][0]["title"],
        "Warmup 500 steps"
    );
    assert_eq!(asked["state"]["best_so_far"]["result"], "loss=2.3 (run 2)");

    // Turned off, nothing is asked.
    set(format!("{url}/v1/verdicts"), false).await;
    let before = seen.lock().unwrap().len();
    let out = run(&ctx, "experiment_create", &args.to_string()).await;
    assert_ne!(out.summary, "Placement doubted");
    assert_eq!(seen.lock().unwrap().len(), before);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_research_reply_is_checked_against_its_runs(pool: PgPool) {
    use obleth_chat::{
        auth::{Identity, Role},
        decisions::{Asker, Decisions},
        research::{self, report, tools},
    };
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let sandbox = sandboxes.get(owner, conversation).await.unwrap().unwrap();
    let (project, id, baseline, warmup) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Study')")
        .bind(project)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO research(id,project_id,owner_id,conversation_id,goal,metric,direction,run_command) VALUES($1,$2,$3,$4,'Lower loss','loss','min','python train.py')")
        .bind(id).bind(project).bind(owner).bind(conversation)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch,frozen) VALUES($1,$2,'Baseline','research/baseline',TRUE)")
        .bind(baseline).bind(id)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,parent_id,title,branch,frozen) VALUES($1,$2,$3,'Warmup','research/warmup',TRUE)")
        .bind(warmup).bind(id).bind(baseline)
        .execute(&pool).await.unwrap();
    for (number, node, loss) in [(1, baseline, 2.4113), (2, warmup, 2.3148)] {
        sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,metrics,reported,finished_at) VALUES($1,$2,$3,$4,'aaa','completed',$5,$6,TRUE,NOW())")
            .bind(Uuid::new_v4()).bind(id).bind(node).bind(number).bind(loss).bind(json!({"loss": loss, "tok_s": 1500}))
            .execute(&pool).await.unwrap();
    }
    let research = research::for_project(&pool, project)
        .await
        .unwrap()
        .unwrap();
    let identity = Identity {
        id: owner,
        username: "test-admin".into(),
        display_name: "Test admin".into(),
        role: Role::Admin,
        session: None,
    };
    let decisions = Decisions::new(pool.clone(), None);
    let ask = Asker {
        decisions: &decisions,
        gateway: None,
        user: &identity,
    };
    let (url, seen) = verdicts_endpoint(0.1).await;
    sqlx::query("UPDATE decisions SET endpoint='custom', url=$1")
        .bind(format!("{url}/v1/verdicts"))
        .execute(&pool)
        .await
        .unwrap();
    let saved = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<Value>>("SELECT report_check FROM research")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    // A wrong value and a run that doesn't exist are found in code; a cause goes to the check.
    let reply = "Round done.\n\n- Run 2 (warmup) reached loss 2.29, the best so far.\n- Run 1 is the baseline at loss 2.41.\n- Run 7 is still to come.\n\nThe warmup helped because early steps were unstable in run 1.";
    let entry = report::check(&pool, Some(ask), &research, reply)
        .await
        .unwrap();
    assert_eq!(entry["tool"], "report_check");
    assert_eq!(entry["flagged"], true);
    assert_eq!(
        entry["summary"],
        "Checked 4 statements against the runs: 3 don't match"
    );
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.contains("Run 2 printed loss=2.3148, not 2.29."),
        "{detail}"
    );
    assert!(detail.contains("There is no run 7."), "{detail}");
    assert!(
        detail.contains(
            "A check by judge-31b doubts the runs support this: it gives 10% that they do."
        ),
        "{detail}"
    );
    let asked = seen.lock().unwrap()[0].clone();
    assert_eq!(asked["questions"].as_object().unwrap().len(), 1);
    assert!(asked["questions"]["s1"]["instructions"]
        .as_str()
        .unwrap()
        .contains("The warmup helped because"));
    assert_eq!(asked["state"]["runs"][1]["printed"]["loss"], 2.3148);
    let found = saved().await.unwrap();
    assert_eq!(found["problems"].as_array().unwrap().len(), 3);

    // The next research turn is told what to correct.
    let prompt = tools::prompt(&pool, &tools::Standing::Here(research.clone()), &sandbox).await;
    assert!(prompt.contains("## Your last report"), "{prompt}");
    assert!(
        prompt.contains("Run 2 printed loss=2.3148, not 2.29."),
        "{prompt}"
    );

    // A corrected reply clears it; a reply that cites no run asks nothing.
    let entry = report::check(
        &pool,
        Some(ask),
        &research,
        "Run 2 reached loss 2.31 (run 1: 2.41).",
    )
    .await
    .unwrap();
    assert_eq!(entry["flagged"], false);
    assert_eq!(
        entry["summary"],
        "Checked 1 statement against the runs: they match"
    );
    assert_eq!(saved().await, None);
    let before = seen.lock().unwrap().len();
    assert!(
        report::check(&pool, Some(ask), &research, "Shall I start the next round?")
            .await
            .is_none()
    );
    assert_eq!(seen.lock().unwrap().len(), before);

    // With report checks off, values are still checked but nothing is asked.
    sqlx::query("UPDATE decisions SET check_reports=FALSE")
        .execute(&pool)
        .await
        .unwrap();
    let entry = report::check(
        &pool,
        Some(ask),
        &research,
        "Run 2 is better because of the warmup, at loss 2.31.",
    )
    .await
    .unwrap();
    assert_eq!(entry["flagged"], false);
    assert_eq!(seen.lock().unwrap().len(), before);
}

#[sqlx::test(migrations = "./migrations")]
async fn people_see_what_their_own_workspace_uses_and_when_it_sleeps(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let session = login(&app).await;
    let usage = || {
        let app = app.clone();
        let session = session.clone();
        async move {
            let response = app
                .oneshot(req(
                    "/api/workspaces/usage",
                    "localhost:8085",
                    &session,
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_str::<Value>(&text(response).await).unwrap()
        }
    };
    // Before a workspace was ever started: what one may use, and nothing else.
    let none = usage().await;
    assert_eq!(none["status"], "none", "{none}");
    assert!(none["limits"]["cpuMillis"].as_i64().unwrap() > 0, "{none}");
    assert!(none["limits"]["memoryBytes"].as_i64().unwrap() > 0);
    assert!(none.get("cpuMillis").is_none());

    kube.set_pod(Some("127.0.0.1"));
    workspace(&pool, 3000, "running").await;
    sqlx::query("UPDATE sandbox_pods SET disk_bytes = 1500000")
        .execute(&pool)
        .await
        .unwrap();
    let running = usage().await;
    assert_eq!(running["status"], "running", "{running}");
    assert_eq!(running["cpuMillis"], 250);
    assert_eq!(running["memoryBytes"], 64 * 1024 * 1024);
    assert_eq!(running["diskBytes"], 1500000);
    let idle = running["idleMinutes"].as_i64().unwrap();
    // No retention is set, so the card promises no deletion date.
    assert!(running["retentionMinutes"].is_null(), "{running}");
    let last: chrono::DateTime<chrono::Utc> =
        running["lastUsedAt"].as_str().unwrap().parse().unwrap();
    let stops: chrono::DateTime<chrono::Utc> =
        running["stopsAt"].as_str().unwrap().parse().unwrap();
    assert_eq!((stops - last).num_minutes(), idle);

    // Asleep: the files' size stays, the live numbers and the stop time go.
    sqlx::query("UPDATE sandbox_pods SET status = 'stopped'")
        .execute(&pool)
        .await
        .unwrap();
    let asleep = usage().await;
    assert_eq!(asleep["status"], "stopped");
    assert_eq!(asleep["cpuMillis"], Value::Null);
    assert_eq!(asleep["stopsAt"], Value::Null);
    assert_eq!(asleep["diskBytes"], 1500000);

    // Signed out, nothing is said.
    let response = app
        .clone()
        .oneshot(req(
            "/api/workspaces/usage",
            "localhost:8085",
            &(String::new(), String::new()),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
async fn administrators_see_open_workspaces_stop_them_and_count_refusals(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let session = login(&app).await;
    workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM sandbox_pods")
        .fetch_one(&pool)
        .await
        .unwrap();
    let overview = |days: i32| {
        let app = app.clone();
        let session = session.clone();
        async move {
            let response = app
                .oneshot(req(
                    &format!("/api/admin/workspaces?days={days}"),
                    "localhost:8085",
                    &session,
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_str::<Value>(&text(response).await).unwrap()
        }
    };
    let o = overview(1).await;
    assert_eq!(o["now"]["inUse"], 1, "{o}");
    assert_eq!(o["metrics"], true);
    let open = &o["open"][0];
    assert_eq!(open["kind"], "workspace");
    assert_eq!(open["chats"], 1);
    assert_eq!(open["previews"], 1);
    assert_eq!(open["cpuMillis"], 250);
    assert_eq!(open["memoryBytes"], 64 << 20);
    assert!(open["stopsAt"].is_string());
    assert_eq!(o["history"]["totals"]["people"], 1);
    assert_eq!(o["slots"], 8);
    let runs = o["history"]["sessions"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["kind"], "workspace");
    assert!(runs[0]["startedAt"].is_string());
    assert!(runs[0]["stoppedAt"].is_null(), "still open");
    assert!(
        !o["history"].to_string().contains(&owner.to_string()),
        "the history names nobody"
    );
    assert!(o["history"]["ready"]["browser"]
        .as_array()
        .unwrap()
        .is_empty());

    // An administrator stops it: the pod goes, its run ends and the stop is recorded.
    let stop = |kind: &'static str| {
        let app = app.clone();
        let session = session.clone();
        async move {
            let response = app
                .oneshot(req(
                    "/api/admin/workspaces/stop",
                    "localhost:8085",
                    &session,
                    Some(json!({"kind": kind, "ownerId": owner})),
                ))
                .await
                .unwrap();
            serde_json::from_str::<Value>(&text(response).await).unwrap()
        }
    };
    assert_eq!(stop("workspace").await["stopped"], true);
    assert_eq!(pod_record(&pool).await, ("stopped".into(), None, None));
    assert!(kube
        .seen()
        .iter()
        .any(|r| r == &format!("DELETE /api/v1/namespaces/nowhere/pods/sbx-{POD_SLUG}")));
    let ended: Option<String> =
        sqlx::query_scalar("SELECT outcome FROM workspace_sessions WHERE stopped_at IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ended.as_deref(), Some("stopped"));
    assert_eq!(
        stop("workspace").await["stopped"],
        false,
        "nothing left to stop"
    );
    assert!(stop("rocket").await["stopped"].is_null());

    // A start turned away because every slot was in use counts as refused, not as a run.
    sqlx::query("UPDATE sandbox_pods SET status='starting'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sandbox_pods SET status='error',error_message='All workspace slots are in use right now. Try again in a few minutes.'")
        .execute(&pool)
        .await
        .unwrap();
    let o = overview(7).await;
    assert_eq!(o["history"]["totals"]["refused"], 1, "{o}");
    assert_eq!(o["history"]["totals"]["starts"], 1);
    assert_eq!(o["now"]["workspaces"]["error"], 1);
    let runs = o["history"]["sessions"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "a refused start is no run");
    assert!(runs[0]["stoppedAt"].is_string());
    assert_eq!(runs[0]["outcome"], "stopped");
    // Longer periods show days, not single runs.
    let month = overview(28).await;
    assert!(month["history"].get("sessions").is_none());
    assert_eq!(month["history"]["ready"], o["history"]["ready"]);
    assert_eq!(month["history"]["totals"]["starts"], 1);
    let audit: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE action='workspaces.stop'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audit, 1);
}

fn delete_request(path: &str, session: &(String, String)) -> Request<Body> {
    Request::builder()
        .method("DELETE")
        .uri(path)
        .header("host", "localhost:8085")
        .header("origin", ORIGIN)
        .header("cookie", &session.0)
        .header("x-csrf-token", &session.1)
        .body(Body::empty())
        .unwrap()
}

/// Deleting a chat's workspace on Compute deletes its folder and nothing else: the
/// person's volume stays, with whatever else is in it, also when it was their last one.
#[sqlx::test(migrations = "./migrations")]
async fn deleting_the_last_workspace_keeps_the_volume(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{conversation}/workspace"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let seen = kube.seen();
    assert!(
        !seen.iter().any(|r| r.contains("persistentvolumeclaims/")),
        "{seen:?}"
    );
    assert_eq!(kube.volumes(), [POD_SLUG]);
    // The person's record stays, so the volume is theirs when a workspace next starts.
    let pods: Vec<String> = sqlx::query_scalar("SELECT slug FROM sandbox_pods")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(pods, [POD_SLUG]);
    let projects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandboxes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(projects, 0);
    // The chat stays.
    let chats: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(chats, 1);
}

/// Runs the reconciler until `done` says so, for five seconds at most.
async fn reconcile_until(sandboxes: &Sandboxes, mut done: impl FnMut() -> bool) -> bool {
    let stop = CancellationToken::new();
    let worker = tokio::spawn(sandboxes.clone().worker(stop.clone()));
    let mut ok = done();
    for _ in 0..50 {
        if ok {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        ok = done();
    }
    stop.cancel();
    worker.await.unwrap();
    ok
}

async fn unused_for_a_month(pool: &PgPool) {
    for table in ["sandbox_pods", "sandboxes"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET last_used_at=NOW()-interval '30 days'"
        )))
        .execute(pool)
        .await
        .unwrap();
    }
}

/// Chat deletes nobody's files for not having been used: a volume left alone for a
/// month is still there, unless an administrator set a retention.
#[sqlx::test(migrations = "./migrations")]
async fn a_volume_unused_for_a_month_is_kept(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    workspace(&pool, 3000, "stopped").await;
    unused_for_a_month(&pool).await;
    // The pass that would have deleted it lists the volumes first.
    let passed = reconcile_until(&sandboxes, || {
        kube.seen()
            .iter()
            .any(|r| r == "GET /api/v1/namespaces/nowhere/persistentvolumeclaims")
    })
    .await;
    assert!(passed, "{:?}", kube.seen());
    assert_eq!(kube.volumes(), [POD_SLUG], "{:?}", kube.seen());
    let pods: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_pods")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pods, 1);
}

/// Where an administrator set a retention, a volume unused that long is deleted.
#[sqlx::test(migrations = "./migrations")]
async fn a_set_retention_deletes_a_volume_unused_that_long(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_retaining(
        pool.clone(),
        Some(DOMAIN),
        Some(kube.clone()),
        Some(Duration::from_secs(7 * 86400)),
    )
    .await;
    login(&app).await;
    workspace(&pool, 3000, "stopped").await;
    unused_for_a_month(&pool).await;
    let deleted = reconcile_until(&sandboxes, || kube.volumes().is_empty()).await;
    assert!(deleted, "{:?}", kube.seen());
    let pods: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_pods")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pods, 0);
}

/// A retention never takes a volume whose workspace is waking: the start in progress
/// keeps it, though the last use is older than the retention.
#[sqlx::test(migrations = "./migrations")]
async fn a_set_retention_keeps_a_volume_while_its_workspace_starts(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_retaining(
        pool.clone(),
        Some(DOMAIN),
        Some(kube.clone()),
        Some(Duration::from_secs(7 * 86400)),
    )
    .await;
    login(&app).await;
    workspace(&pool, 3000, "starting").await;
    unused_for_a_month(&pool).await;
    sqlx::query("UPDATE sandbox_pods SET starting_since=NOW()")
        .execute(&pool)
        .await
        .unwrap();
    let passed = reconcile_until(&sandboxes, || {
        kube.seen()
            .iter()
            .any(|r| r == "GET /api/v1/namespaces/nowhere/persistentvolumeclaims")
    })
    .await;
    assert!(passed, "{:?}", kube.seen());
    assert_eq!(kube.volumes(), [POD_SLUG], "{:?}", kube.seen());
    let released: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_volumes_released")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(released, 0);
    let pods: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_pods")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pods, 1);
}

/// A volume Chat's database has no record of is left alone: a database restored from
/// an older backup, or a new one in a namespace already in use, must not cost people
/// their files. A pod without a record holds nothing and still goes.
#[sqlx::test(migrations = "./migrations")]
async fn a_volume_without_a_record_is_left_alone(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    let pod_gone = reconcile_until(&sandboxes, || kube.pods.lock().unwrap().is_empty()).await;
    assert!(pod_gone, "{:?}", kube.seen());
    assert_eq!(kube.volumes(), [POD_SLUG], "{:?}", kube.seen());
}

/// Deleting an account deletes its volume: the record goes with the account, and Chat
/// notes the volume as released for the reconciler to remove.
#[sqlx::test(migrations = "./migrations")]
async fn the_volume_of_a_deleted_account_is_deleted(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let released: Vec<String> = sqlx::query_scalar("SELECT slug FROM sandbox_volumes_released")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(released, [POD_SLUG]);
    let deleted = reconcile_until(&sandboxes, || kube.volumes().is_empty()).await;
    assert!(deleted, "{:?}", kube.seen());
}

/// A folder gets on the list of folders to remove in one way: its workspace's record was
/// deleted, here with its chat. Chat removes no folder for having no record. The list is
/// forgotten with the person's pod record, whose volume goes as a whole.
#[sqlx::test(migrations = "./migrations")]
async fn a_deleted_chats_folder_is_recorded_for_removal(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_volumes(&[POD_SLUG]);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    let conversation = workspace(&pool, 3000, "stopped").await;
    let (folder, pod, owner): (String, Uuid, Uuid) = sqlx::query_as(
        "SELECT s.slug, s.pod_id, c.owner_id FROM sandboxes s JOIN conversations c ON c.id=s.conversation_id WHERE c.id=$1",
    )
    .bind(conversation)
    .fetch_one(&pool)
    .await
    .unwrap();
    let released = || async {
        sqlx::query_as::<_, (String, Uuid)>("SELECT slug, pod_id FROM sandbox_folders_released")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    assert!(released().await.is_empty());
    sqlx::query("DELETE FROM conversations WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(released().await, [(folder, pod)]);

    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let deleted = reconcile_until(&sandboxes, || kube.volumes().is_empty()).await;
    assert!(deleted, "{:?}", kube.seen());
    assert!(released().await.is_empty());
}

/// A temporary chat the cleanup deletes, because its owner left it while a reply ran or
/// it went quiet, stops the person's pod like a chat they deleted themselves.
#[sqlx::test(migrations = "./migrations")]
async fn the_cleanup_of_a_left_temporary_chat_stops_the_pod_and_keeps_the_volume(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (_app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let chat = workspace(&pool, 3000, "running").await;
    sqlx::query("UPDATE conversations SET temporary=TRUE, left_at=NOW() WHERE id=$1")
        .bind(chat)
        .execute(&pool)
        .await
        .unwrap();
    let store = obleth_chat::store::Store::new(pool.clone());
    obleth_chat::retention::sweep_temporary_once(&store, Some(&sandboxes)).await;
    let pod_deleted = || {
        kube.seen().contains(&format!(
            "DELETE /api/v1/namespaces/nowhere/pods/sbx-{POD_SLUG}"
        ))
    };
    for _ in 0..50 {
        if pod_deleted() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(pod_deleted(), "{:?}", kube.seen());
    let status: String = sqlx::query_scalar("SELECT status FROM sandbox_pods")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "stopped");
    assert!(
        !kube
            .seen()
            .iter()
            .any(|r| r.contains("persistentvolumeclaims/")),
        "{:?}",
        kube.seen()
    );
}

/// Deleting the chat that was the person's last workspace stops their pod at once, as
/// going idle would, and keeps the volume; with another chat's workspace still in it,
/// the pod keeps running.
#[sqlx::test(migrations = "./migrations")]
async fn deleting_the_last_chat_with_a_workspace_stops_the_pod_and_keeps_the_volume(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let first = workspace(&pool, 3000, "running").await;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM conversations WHERE id=$1")
        .bind(first)
        .fetch_one(&pool)
        .await
        .unwrap();
    let second = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations(id,owner_id,title,model) VALUES($1,$2,'Other','m')")
        .bind(second)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sandboxes(id,conversation_id,owner_id,slug,pod_id,port) SELECT $1,$2,$3,'qrstuvwxyz012345',id,3001 FROM sandbox_pods")
        .bind(Uuid::new_v4())
        .bind(second)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let status = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM sandbox_pods")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let pod_deleted = || {
        kube.seen().contains(&format!(
            "DELETE /api/v1/namespaces/nowhere/pods/sbx-{POD_SLUG}"
        ))
    };
    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{first}"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(status().await, "running");
    assert!(!pod_deleted(), "{:?}", kube.seen());

    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{second}"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    for _ in 0..50 {
        if pod_deleted() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(pod_deleted(), "{:?}", kube.seen());
    assert_eq!(status().await, "stopped");
    assert!(
        !kube
            .seen()
            .iter()
            .any(|r| r.contains("persistentvolumeclaims/")),
        "{:?}",
        kube.seen()
    );
}

/// Runs the browser reconciler until `done` says so, for five seconds at most.
async fn reconcile_browsers_until(browsers: &Browsers, mut done: impl FnMut() -> bool) -> bool {
    let stop = CancellationToken::new();
    let worker = tokio::spawn(browsers.clone().worker(stop.clone()));
    let mut ok = done();
    for _ in 0..50 {
        if ok {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        ok = done();
    }
    stop.cancel();
    worker.await.unwrap();
    ok
}

/// A person's browser profile, unused for a month, on record and on the cluster.
async fn old_browser_profile(pool: &PgPool, kube: &FakeKube) {
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name) VALUES($1,'browsing','Browsing')")
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO browsers(id,owner_id,slug,status,last_used_at) VALUES($1,$2,$3,'stopped',NOW()-interval '30 days')")
        .bind(Uuid::new_v4())
        .bind(owner)
        .bind(SLUG)
        .execute(pool)
        .await
        .unwrap();
    *kube.browser_volumes.lock().unwrap() = vec![SLUG.to_owned()];
}

/// A browser profile holds the person's saved sign-ins: unused for a month, it is still
/// there unless an administrator set a retention.
#[sqlx::test(migrations = "./migrations")]
async fn a_browser_profile_unused_for_a_month_is_kept(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    old_browser_profile(&pool, &kube).await;
    let browsers = browsers(pool.clone(), kube.clone(), None).await;
    // The pass that would have deleted it lists the volumes last.
    let passed = reconcile_browsers_until(&browsers, || {
        kube.seen()
            .iter()
            .any(|r| r == "GET /api/v1/namespaces/nowhere/persistentvolumeclaims")
    })
    .await;
    assert!(passed, "{:?}", kube.seen());
    assert_eq!(
        *kube.browser_volumes.lock().unwrap(),
        [SLUG],
        "{:?}",
        kube.seen()
    );
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM browsers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(records, 1);
}

/// Where an administrator set a retention, a browser profile unused that long goes.
#[sqlx::test(migrations = "./migrations")]
async fn a_set_retention_deletes_a_browser_profile_unused_that_long(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    old_browser_profile(&pool, &kube).await;
    let browsers = browsers(
        pool.clone(),
        kube.clone(),
        Some(Duration::from_secs(7 * 86400)),
    )
    .await;
    let deleted = reconcile_browsers_until(&browsers, || {
        kube.browser_volumes.lock().unwrap().is_empty()
    })
    .await;
    assert!(deleted, "{:?}", kube.seen());
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM browsers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(records, 0);
}

/// When the cluster refuses to delete the pod of a person's last deleted chat, the stop
/// stays owed and the reconciler retries it, instead of the pod running on under a record
/// that says it stopped.
#[sqlx::test(migrations = "./migrations")]
async fn a_failed_stop_after_the_last_chat_is_retried(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    let admin = login(&app).await;
    let chat = workspace(&pool, 3000, "running").await;
    kube.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{chat}"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let record = || async {
        sqlx::query_as::<_, (String, bool)>("SELECT status, stop_owed FROM sandbox_pods")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let pod_delete = format!("DELETE /api/v1/namespaces/nowhere/pods/sbx-{POD_SLUG}");
    for _ in 0..50 {
        if kube.seen().contains(&pod_delete) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(kube.seen().contains(&pod_delete), "{:?}", kube.seen());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(record().await, ("stopped".to_owned(), true));
    assert_eq!(kube.pods.lock().unwrap().len(), 1);

    kube.down.store(false, std::sync::atomic::Ordering::SeqCst);
    let stopped = reconcile_until(&sandboxes, || kube.pods.lock().unwrap().is_empty()).await;
    assert!(stopped, "{:?}", kube.seen());
    for _ in 0..50 {
        if !record().await.1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(record().await, ("stopped".to_owned(), false));
}

/// A browser whose record is made while the reconciler runs keeps its profile volume:
/// the records are read after the cluster is listed, never from before.
#[sqlx::test(migrations = "./migrations")]
async fn a_browser_made_during_a_pass_keeps_its_profile(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name) VALUES($1,'browsing','Browsing')")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    *kube.browser_volumes.lock().unwrap() = vec![SLUG.to_owned()];
    *kube.on_list.lock().unwrap() = Some((
        pool.clone(),
        format!(
            "INSERT INTO browsers(id,owner_id,slug) VALUES('{}','{owner}','{SLUG}')",
            Uuid::new_v4()
        ),
    ));
    let browsers = browsers(pool.clone(), kube.clone(), None).await;
    let passed = reconcile_browsers_until(&browsers, || {
        kube.seen()
            .iter()
            .any(|r| r == "GET /api/v1/namespaces/nowhere/persistentvolumeclaims")
    })
    .await;
    assert!(passed, "{:?}", kube.seen());
    assert_eq!(
        *kube.browser_volumes.lock().unwrap(),
        [SLUG],
        "{:?}",
        kube.seen()
    );
}

/// A retention never takes a browser profile while its browser starts, though its last
/// use is older than the retention.
#[sqlx::test(migrations = "./migrations")]
async fn a_set_retention_keeps_a_browser_profile_while_it_starts(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    old_browser_profile(&pool, &kube).await;
    sqlx::query("UPDATE browsers SET status='starting', starting_since=NOW()")
        .execute(&pool)
        .await
        .unwrap();
    let browsers = browsers(
        pool.clone(),
        kube.clone(),
        Some(Duration::from_secs(7 * 86400)),
    )
    .await;
    let passed = reconcile_browsers_until(&browsers, || {
        kube.seen()
            .iter()
            .any(|r| r == "GET /api/v1/namespaces/nowhere/persistentvolumeclaims")
    })
    .await;
    assert!(passed, "{:?}", kube.seen());
    assert_eq!(
        *kube.browser_volumes.lock().unwrap(),
        [SLUG],
        "{:?}",
        kube.seen()
    );
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM browsers")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(records, 1);
}

/// A start turned away for want of storage counts as refused in the usage figures, as
/// one turned away for want of a slot does, for workspaces and browsers alike.
#[sqlx::test(migrations = "./migrations")]
async fn a_start_refused_for_storage_counts_as_refused(pool: PgPool) {
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name) VALUES($1,'refused','Refused')")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sandbox_pods(id,owner_id,slug,status) VALUES($1,$2,$3,'starting')")
        .bind(Uuid::new_v4())
        .bind(owner)
        .bind(POD_SLUG)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO browsers(id,owner_id,slug,status) VALUES($1,$2,$3,'starting')")
        .bind(Uuid::new_v4())
        .bind(owner)
        .bind(SLUG)
        .execute(&pool)
        .await
        .unwrap();
    for table in ["sandbox_pods", "browsers"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE {table} SET status='error', error_message='There is no storage left for another volume. This will not clear by waiting.'")))
            .execute(&pool)
            .await
            .unwrap();
    }
    let outcomes: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT kind, outcome FROM workspace_sessions ORDER BY kind")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        outcomes,
        [
            ("browser".to_owned(), Some("full".to_owned())),
            ("workspace".to_owned(), Some("full".to_owned()))
        ]
    );
}

fn console_request(conversation: Uuid, session: &(String, String), body: &Value) -> Request<Body> {
    req(
        &format!("/api/conversations/{conversation}/workspace/console"),
        "localhost:8085",
        session,
        Some(body.clone()),
    )
}

async fn kept_console(pool: &PgPool) -> Vec<(String, String, String)> {
    let entries: Option<Value> = sqlx::query_scalar("SELECT entries FROM sandbox_consoles")
        .fetch_optional(pool)
        .await
        .unwrap();
    entries
        .and_then(|e| e.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|e| {
            (
                e["page"].as_str().unwrap().to_owned(),
                e["level"].as_str().unwrap().to_owned(),
                e["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// What the person's open preview logged reaches Chat only for their own workspace,
/// checked and clipped, a bounded number of times a minute, and Clear empties it.
#[sqlx::test(migrations = "./migrations")]
async fn the_preview_console_is_kept_for_the_owner_only(pool: PgPool) {
    let app = app(pool.clone(), Some(DOMAIN)).await;
    let admin = login(&app).await;
    let conversation = workspace(&pool, 3000, "running").await;
    let send = |body: Value| {
        let app = app.clone();
        let request = console_request(conversation, &admin, &body);
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let long = "x".repeat(5000);
    assert_eq!(
        send(json!({"page":"p1","entries":[
            {"level":"log","text":"hello","at":1.7e12},
            {"level":"error","text":long,"at":1.7e12}
        ]}))
        .await,
        StatusCode::NO_CONTENT
    );
    let kept = kept_console(&pool).await;
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0], ("p1".into(), "log".into(), "hello".into()));
    assert!(kept[1].2.chars().count() <= 2000, "{}", kept[1].2.len());
    // Anything but the page's own shape is refused.
    for bad in [
        json!({"page":"p1","entries":[{"level":"fatal","text":"x"}]}),
        json!({"page":"../x","entries":[{"level":"log","text":"x"}]}),
        json!({"page":"p1","entries":[{"level":"log","text":"x"}],"extra":1}),
    ] {
        assert!(send(bad.clone()).await.is_client_error(), "{bad}");
    }
    assert_eq!(kept_console(&pool).await.len(), 2);

    // Someone else's workspace in another chat is not found.
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name) VALUES($1,'other','Other')")
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    let theirs = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations(id,owner_id,title,model) VALUES($1,$2,'Theirs','m')")
        .bind(theirs)
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    let pod = Uuid::new_v4();
    sqlx::query("INSERT INTO sandbox_pods(id,owner_id,slug,status) VALUES($1,$2,'podslug000000002','stopped')")
        .bind(pod)
        .bind(other)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sandboxes(id,conversation_id,owner_id,slug,pod_id,port) VALUES($1,$2,$3,'qrstuvwxyzabcdef',$4,3000)")
        .bind(Uuid::new_v4())
        .bind(theirs)
        .bind(other)
        .bind(pod)
        .execute(&pool)
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(console_request(
            theirs,
            &admin,
            &json!({"page":"p1","entries":[{"level":"log","text":"mine now"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_consoles")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{theirs}/workspace/console"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // A page that never stops logging is held to a number of writes a minute.
    let mut refused = 0;
    for n in 0..130 {
        let status =
            send(json!({"page":"p2","entries":[{"level":"log","text":format!("tick {n}")}]})).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            refused += 1;
        } else {
            assert_eq!(status, StatusCode::NO_CONTENT);
        }
    }
    assert!(refused > 0);
    let kept = kept_console(&pool).await;
    assert!(kept.len() <= 200, "{}", kept.len());

    // Clear empties what the model would read.
    let response = app
        .clone()
        .oneshot(delete_request(
            &format!("/api/conversations/{conversation}/workspace/console"),
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(kept_console(&pool).await.is_empty());
}

/// A pod that runs commands in a folder of its own on this machine.
fn running_pod(kube: &FakeKube) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("workspace")).unwrap();
    std::fs::create_dir_all(home.path().join("tmp")).unwrap();
    *kube.home.lock().unwrap() = Some(home.path().into());
    kube.set_pod(Some("127.0.0.1"));
    home
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn project(sandboxes: &Sandboxes, pool: &PgPool) -> obleth_chat::sandbox::Sandbox {
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM sandboxes WHERE slug=$1")
        .bind(SLUG)
        .fetch_one(pool)
        .await
        .unwrap();
    sandboxes.viewable(SLUG, owner).await.unwrap().unwrap()
}

/// As the reconciler leaves an unused project: its server stopped, nothing shown.
async fn sleep(sandboxes: &Sandboxes, pool: &PgPool) {
    let sandbox = project(sandboxes, pool).await;
    obleth_chat::sandbox::tools::stop_server(sandboxes, &sandbox).await;
    sqlx::query("UPDATE sandboxes SET preview_port=NULL")
        .execute(pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn a_server_the_model_started_comes_back_for_readers(pool: PgPool) {
    use obleth_chat::sandbox::tools;
    let kube = Arc::new(FakeKube::default());
    let home = running_pod(&kube);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let conversation = workspace(&pool, 3000, "running").await;
    sleep(&sandboxes, &pool).await;
    share_app(&app, &admin, conversation).await;

    // Awake with nothing to run: the reader hears so at once.
    let (status, link) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::OK, "{link}");
    assert_eq!(
        (&link["running"], &link["idle"]),
        (&json!(false), &json!(true))
    );

    let port = free_port();
    let run = |command: String| {
        let (sandboxes, pool) = (sandboxes.clone(), pool.clone());
        async move {
            let sandbox = project(&sandboxes, &pool).await;
            let args = json!({"command":command,"port":port}).to_string();
            tools::run(&sandboxes, &sandbox, "start_server", &args).await
        }
    };
    let started = run(format!("python3 -m http.server {port} --bind 127.0.0.1")).await;
    assert!(started.ok, "{}", started.output);
    let cookie = enter_shared(&app, &reader).await;
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::OK);

    // After a sleep the reader's visit starts it again.
    sleep(&sandboxes, &pool).await;
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    let (_, link) = address_link(&app, &reader, "").await;
    assert_eq!(
        (&link["running"], &link["idle"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::OK);

    // One that answered only after Chat had given up on it, or whose replica stopped,
    // is found by the next visit instead of sending the reader round in circles.
    sqlx::query("UPDATE sandboxes SET preview_port=NULL")
        .execute(&pool)
        .await
        .unwrap();
    let (_, link) = address_link(&app, &reader, "").await;
    assert_eq!(link["running"], true);
    let shown: Option<i32> = sqlx::query_scalar("SELECT preview_port FROM sandboxes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(shown, Some(i32::from(port)));

    // A notebook server, here a stand-in of that name, is the owner's alone.
    let tool = home.path().join("workspace").join(SLUG).join("jupyter-lab");
    std::fs::write(&tool, STAND_IN).unwrap();
    let started = run(format!("python3 ./jupyter-lab {port}")).await;
    assert!(started.ok, "{}", started.output);
    assert!(started.output.contains("only they can open it"));
    assert_eq!(status_of(&app, "/", &cookie).await, StatusCode::NOT_FOUND);
    let (status, _) = address_link(&app, &reader, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A command that ends at once is not kept.
    let failed = run("echo no; exit 3".into()).await;
    assert!(!failed.ok);
    let kept: Option<String> = sqlx::query_scalar("SELECT server_command FROM sandboxes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, None);
    sleep(&sandboxes, &pool).await;
}

/// A stand-in under the name of a tool that runs code; it answers as a plain file server.
const STAND_IN: &str = "import http.server, sys\nhttp.server.HTTPServer(('127.0.0.1', int(sys.argv[1])), http.server.SimpleHTTPRequestHandler).serve_forever()\n";

/// Which start of a server the project's record is at.
async fn starts(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT server_starts FROM sandboxes")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn begun(pool: &PgPool, home: &std::path::Path, number: i64) {
    let pid = home.join(format!("tmp/obleth-{SLUG}.pid"));
    for _ in 0..200 {
        if starts(pool).await == number
            && std::fs::read_to_string(&pid).is_ok_and(|p| !p.is_empty())
        {
            // The start keeps its command right after its process exists.
            tokio::time::sleep(Duration::from_millis(500)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("start {number} never began");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_start_that_was_replaced_records_nothing(pool: PgPool) {
    use obleth_chat::sandbox::tools;
    let kube = Arc::new(FakeKube::default());
    let home = running_pod(&kube);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    workspace(&pool, 3000, "running").await;
    sleep(&sandboxes, &pool).await;
    let folder = home.path().join("workspace").join(SLUG);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ttyd"), STAND_IN).unwrap();
    let sandbox = project(&sandboxes, &pool).await;
    let port = free_port();
    let run = |command: String| {
        let (sandboxes, sandbox) = (sandboxes.clone(), sandbox.clone());
        async move {
            let args = json!({"command":command,"port":port}).to_string();
            tools::run(&sandboxes, &sandbox, "start_server", &args).await
        }
    };
    let record = || async {
        sqlx::query_as::<_, (Option<i32>, bool, Option<String>)>(
            "SELECT preview_port,owner_only,server_command FROM sandboxes",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let terminal = format!("python3 ./ttyd {port}");

    // An app that never answers, and a terminal started over it on the same port.
    let before = starts(&pool).await;
    let first = tokio::spawn(run("sleep 600".into()));
    begun(&pool, home.path(), before + 1).await;
    let second = run(terminal.clone()).await;
    assert!(second.ok, "{}", second.output);
    let first = tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .expect("the first start stops waiting")
        .unwrap();
    assert!(
        first.ok && first.output.contains("replaced"),
        "{}",
        first.output
    );
    assert_eq!(first.preview, None);
    let expected = (Some(i32::from(port)), true, Some(terminal.clone()));
    assert_eq!(record().await, expected);

    // Chat starting a kept command again leaves the newer server be too, though the
    // project has a dev server Chat could start instead.
    let bin = folder.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("vite"), "").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(bin.join("vite"), mode).unwrap();
    }
    std::fs::write(
        folder.join("package.json"),
        r#"{"scripts":{"dev":"sleep 600"}}"#,
    )
    .unwrap();
    sleep(&sandboxes, &pool).await;
    sqlx::query("UPDATE sandboxes SET server_command='sleep 600'")
        .execute(&pool)
        .await
        .unwrap();
    std::fs::remove_file(home.path().join(format!("tmp/obleth-{SLUG}.pid"))).ok();
    let before = starts(&pool).await;
    let again = {
        let (sandboxes, sandbox) = (sandboxes.clone(), sandbox.clone());
        tokio::spawn(async move { tools::ensure_dev_server(&sandboxes, &sandbox).await })
    };
    begun(&pool, home.path(), before + 1).await;
    let second = run(terminal).await;
    assert!(second.ok, "{}", second.output);
    let found = tokio::time::timeout(Duration::from_secs(30), again)
        .await
        .expect("the first start stops waiting")
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        (found.port, found.started, found.kind.as_str()),
        (port, false, "private")
    );
    assert_eq!(record().await, expected);
    assert_eq!(starts(&pool).await, before + 2);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
    sleep(&sandboxes, &pool).await;
}

/// Another replica's start has no turn to wait for here: what an earlier one writes late
/// counts for nothing.
#[sqlx::test(migrations = "./migrations")]
async fn a_late_look_never_opens_a_newer_servers_preview(pool: PgPool) {
    use obleth_chat::sandbox::tools;
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let port = serve_answer("/token", r#"{"token":""}"#).await;
    workspace(&pool, port, "running").await;
    // The record in hand is of the start before.
    let old = project(&sandboxes, &pool).await;
    sqlx::query("UPDATE sandboxes SET server_starts=server_starts+1,preview_port=NULL")
        .execute(&pool)
        .await
        .unwrap();
    tools::check_shared(&sandboxes, &old).await.unwrap();
    let shown: Option<i32> = sqlx::query_scalar("SELECT preview_port FROM sandboxes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(shown, None);
}

/// A look that found a server running records it only as the start it looked at: another
/// replica may begin the next one, which this replica holds no turn for, meanwhile.
#[sqlx::test(migrations = "./migrations")]
async fn a_look_that_another_start_overtook_records_nothing(pool: PgPool) {
    use obleth_chat::sandbox::tools;
    let kube = Arc::new(FakeKube::default());
    let home = running_pod(&kube);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    let port = serve_answer("/", "an app").await;
    workspace(&pool, port, "running").await;
    std::fs::create_dir_all(home.path().join("workspace").join(SLUG)).unwrap();
    sqlx::query("UPDATE sandboxes SET preview_port=NULL")
        .execute(&pool)
        .await
        .unwrap();
    let file = |name: &str| home.path().join(format!("tmp/obleth-{SLUG}.{name}"));
    std::fs::write(file("port"), port.to_string()).unwrap();
    std::fs::write(file("kind"), "custom").unwrap();
    // The look reads the server's process from a pipe, so it waits there for us.
    let pid = file("pid");
    let made = std::process::Command::new("mkfifo").arg(&pid).status();
    assert!(made.unwrap().success());
    let sandbox = project(&sandboxes, &pool).await;
    let look = tokio::spawn(async move { tools::ensure_dev_server(&sandboxes, &sandbox).await });
    // Opening the pipe to write lasts until the look reads it.
    let opened = tokio::task::spawn_blocking(move || {
        let pipe = std::fs::OpenOptions::new().write(true).open(&pid).unwrap();
        (pipe, pid)
    });
    let (mut pipe, pid) = tokio::time::timeout(Duration::from_secs(14), opened)
        .await
        .expect("the look reads the process")
        .unwrap();
    sqlx::query("UPDATE sandboxes SET server_starts=server_starts+1")
        .execute(&pool)
        .await
        .unwrap();
    std::io::Write::write_all(&mut pipe, std::process::id().to_string().as_bytes()).unwrap();
    drop(pipe);
    let found = look.await.unwrap().unwrap().unwrap();
    std::fs::remove_file(pid).unwrap();
    assert_eq!((found.port, found.answering), (port, false));
    let shown: Option<i32> = sqlx::query_scalar("SELECT preview_port FROM sandboxes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(shown, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_persons_console_reaches_the_model_and_not_the_steps_detail(pool: PgPool) {
    use obleth_chat::sandbox::check;
    let kube = Arc::new(FakeKube::default());
    let _home = running_pod(&kube);
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    login(&app).await;
    workspace(&pool, 3000, "running").await;
    let sandbox = project(&sandboxes, &pool).await;
    sqlx::query("INSERT INTO sandbox_consoles(sandbox_id,page,entries) VALUES($1,'p',$2)")
        .bind(sandbox.id)
        .bind(json!([{"page":"p","level":"log","text":"token=private-1","at":chrono::Utc::now()}]))
        .execute(&pool)
        .await
        .unwrap();
    let ctx = check::Ctx {
        sb: &sandboxes,
        sandbox: &sandbox,
        browsers: None,
        owner: sandbox.owner_id,
        vision: false,
    };
    // With nothing running, and with an app but no browser.
    for ok in [false, true] {
        let checked = check::run(&ctx, "{}").await.outcome;
        assert_eq!(checked.ok, ok, "{}", checked.output);
        assert!(checked.output.contains("private-1"), "{}", checked.output);
        assert!(!checked.detail.contains("private-1"), "{}", checked.detail);
        let port = free_port();
        let args = json!({"command":format!("python3 -m http.server {port}"),"port":port});
        let started = obleth_chat::sandbox::tools::run(
            &sandboxes,
            &sandbox,
            "start_server",
            &args.to_string(),
        )
        .await;
        assert!(started.ok, "{}", started.output);
    }
    sleep(&sandboxes, &pool).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn chats_waiting_for_a_pod_hear_of_its_failure_together(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    kube.set_pod(Some("127.0.0.1"));
    kube.pods.lock().unwrap()[0]["status"] = json!({"phase": "Pending"});
    let (app, sandboxes) = app_with(pool.clone(), Some(DOMAIN), Some(kube.clone())).await;
    login(&app).await;
    workspace(&pool, 3000, "stopped").await;
    let sandbox = project(&sandboxes, &pool).await;
    let fail = async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        kube.pods.lock().unwrap()[0]["status"] = json!({"phase": "Failed"});
    };
    let started = std::time::Instant::now();
    let (a, b, c, ()) = tokio::join!(
        sandboxes.ensure_running(&sandbox),
        sandboxes.ensure_running(&sandbox),
        sandboxes.ensure_running(&sandbox),
        fail,
    );
    for result in [a, b, c] {
        assert!(result.unwrap_err().contains("exited"));
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[sqlx::test(migrations = "./migrations")]
async fn readers_visits_leave_slots_for_owners(pool: PgPool) {
    let kube = Arc::new(FakeKube::default());
    let (app, _) = app_with(pool.clone(), Some(DOMAIN), Some(kube)).await;
    let admin = login(&app).await;
    let reader = reader(&app, &admin).await;
    let slug = |n: usize| format!("sharedapp000000{n}");
    for n in 0..5 {
        let (owner, conversation, pod) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,username,display_name,role) VALUES($1,$2,'O','admin')")
            .bind(owner)
            .bind(format!("owner{n}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversations(id,owner_id,title,model,share_scope,share_preview) VALUES($1,$2,'S','m','signed_in',TRUE)")
            .bind(conversation).bind(owner).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sandbox_pods(id,owner_id,slug,status) VALUES($1,$2,$3,'stopped')")
            .bind(pod)
            .bind(owner)
            .bind(format!("sharedpod000000{n}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sandboxes(id,conversation_id,owner_id,slug,pod_id,port) VALUES($1,$2,$3,$4,$5,3000)")
            .bind(Uuid::new_v4()).bind(conversation).bind(owner).bind(slug(n)).bind(pod)
            .execute(&pool).await.unwrap();
    }
    let open = |n: usize| {
        let (app, path) = (app.clone(), format!("/api/previews/{}", slug(n)));
        let request = req(&path, "localhost:8085", &reader, Some(json!({})));
        async move {
            let response = app.oneshot(request).await.unwrap();
            (response.status(), text(response).await)
        }
    };
    // Half of the eight slots, and the same app again as often as they like.
    for n in [0, 1, 2, 3, 0] {
        let (status, body) = open(n).await;
        assert!(
            status == StatusCode::OK || body.contains("could not start"),
            "{status} {body}"
        );
    }
    let (status, body) = open(4).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");

    // A start that found every slot taken is tried again later, not given up on.
    let full = "UPDATE sandbox_pods SET status='error',starting_since=NOW()-make_interval(secs=>$1), \
        error_message='All workspace slots are in use right now. Try again in a few minutes.' WHERE slug='sharedpod0000000'";
    // The earlier visits' starts have to have ended, or they write over this.
    tokio::time::sleep(Duration::from_secs(1)).await;
    sqlx::query(full).bind(1.0).execute(&pool).await.unwrap();
    let (status, body) = open(0).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("slots are in use"), "{body}");
    sqlx::query(full).bind(60.0).execute(&pool).await.unwrap();
    let (status, body) = open(0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
