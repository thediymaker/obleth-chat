//! How much memory an app's run takes: a loop that gives a megabyte for each item and a
//! second loop that asks a model about each, the shape of "read every file, then ask
//! about it". One test, since the count is of the whole process. Requires a disposable
//! DATABASE_URL.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http_body_util::BodyExt;
use obleth_chat::{
    apps,
    auth::{Auth, AuthConfig},
    gateway::Gateway,
    AppState,
};
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

/// What Rust holds now, and the most it held since the last look.
struct Counted;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
fn grown(by: usize) {
    PEAK.fetch_max(NOW.fetch_add(by, Ordering::Relaxed) + by, Ordering::Relaxed);
}
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grown(layout.size());
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Ordering::Relaxed);
        System.dealloc(at, layout)
    }
}
#[global_allocator]
static COUNTED: Counted = Counted;

/// The most megabytes held above what was held when `work` started.
async fn peak<T>(work: impl std::future::Future<Output = T>) -> (T, usize) {
    let before = NOW.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let done = work.await;
    (done, (PEAK.load(Ordering::Relaxed) - before) / 1_000_000)
}

const ORIGIN: &str = "http://localhost:8085";

struct Fixture {
    app: Router,
    admin: (Uuid, String, String),
    pool: PgPool,
}
impl Fixture {
    async fn new(pool: PgPool) -> Self {
        // A model that takes a moment, so the items asked at once are all held at once.
        let model = post(|body: axum::body::Bytes| async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            Json(json!({"choices": [{"message": {"content": format!("{} bytes", body.len())}}]}))
        });
        let mocks = Router::new()
            .route("/v1/chat/completions", model)
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, mocks).await.unwrap() });
        let pem = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)
            .unwrap()
            .to_pkcs8_pem(Default::default())
            .unwrap();
        let gateway = Gateway::new(
            format!("http://{address}").parse().unwrap(),
            pem.as_bytes(),
            ORIGIN.into(),
            "obleth".into(),
        )
        .unwrap();
        let config = AuthConfig {
            origin: ORIGIN.into(),
            session_hours: 12,
            ..AuthConfig::default()
        };
        let auth = Auth::new(pool.clone(), config).await.unwrap();
        let state = AppState::new(auth, pool.clone(), Some(gateway), 4);
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users(id,username,display_name,role)VALUES($1,'ada','Ada','admin')",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        let token = URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes()));
        sqlx::query("INSERT INTO auth_sessions(token_hash,user_id,expires_at)VALUES($1,$2,NOW()+INTERVAL '1 hour')")
            .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(id).execute(&pool).await.unwrap();
        let csrf = URL_SAFE_NO_PAD.encode(Sha256::digest(
            format!("obleth-chat-csrf:{token}").as_bytes(),
        ));
        Self {
            app: apps::router(state),
            admin: (id, format!("obleth_chat_session={token}"), csrf),
            pool,
        }
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", ORIGIN)
            .header("cookie", &self.admin.1)
            .header("x-csrf-token", &self.admin.2)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = answer.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn published(&self, definition: Value) -> String {
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Reports')")
            .bind(project)
            .bind(self.admin.0)
            .execute(&self.pool)
            .await
            .unwrap();
        let path = format!("/api/projects/{project}/app");
        let (status, made) = self
            .call("POST", &path, json!({"definition": definition}))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let app = made["app"]["id"].as_str().unwrap().to_owned();
        let path = format!("/api/apps/{app}/publish");
        let (status, _) = self.call("POST", &path, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        app
    }

    /// Runs an app over this many items to its end: how it ended, and its error.
    async fn run(&self, app: &str, items: usize) -> (String, String) {
        let mine = format!("/api/apps/{app}/mine");
        let items: Vec<usize> = (0..items).collect();
        let (status, started) = self
            .call("POST", &mine, json!({"inputs": {"files": items}}))
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let run = Uuid::parse_str(started["runId"].as_str().unwrap()).unwrap();
        for _ in 0..1200 {
            let (status, error): (String, Option<String>) =
                sqlx::query_as("SELECT status, error FROM app_runs WHERE id = $1")
                    .bind(run)
                    .fetch_one(&self.pool)
                    .await
                    .unwrap();
            if status != "running" {
                return (status, error.unwrap_or_default());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the run did not end");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_holds_what_its_steps_gave_once_and_only_so_much_of_it(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let definition = json!({
        "inputs": [{"name": "files", "type": "json"}],
        "steps": [
            {"type": "for_each", "id": "texts", "items": "{{inputs.files}}", "steps": [
                {"type": "code", "id": "read", "code": "return 'x'.repeat(1000000);"}
            ]},
            {"type": "for_each", "id": "answers", "items": "{{steps.texts}}", "steps": [
                {"type": "agent", "id": "ask", "model": "small", "prompt": "Sum up: {{item}}"}
            ]}
        ]
    });
    let app = f.published(definition).await;
    // Over the limit it ends with a reason, and long before the replica does. Before
    // there was one, this held 1.3 GB.
    let ((status, error), most) = peak(f.run(&app, 100)).await;
    println!("100 texts of 1 MB kept: {status}, at most {most} MB held");
    assert_eq!(status, "failed");
    assert!(error.contains("more than 32 MB"), "{error}");
    assert!(most < 80, "{most} MB");
    let ((status, error), most) = peak(f.run(&app, 25)).await;
    println!("25 texts of 1 MB kept: {status}, at most {most} MB held");
    assert_eq!((status.as_str(), error.as_str()), ("completed", ""));
    assert!(most < 80, "{most} MB");

    // What an item is done with is not held, so a loop goes through any amount.
    let app = f
        .published(json!({
            "inputs": [{"name": "files", "type": "json"}],
            "steps": [{"type": "for_each", "id": "answers", "items": "{{inputs.files}}", "steps": [
                {"type": "code", "id": "read", "code": "return 'x'.repeat(1000000);"},
                {"type": "agent", "id": "ask", "model": "small", "prompt": "Sum up: {{steps.read}}"}
            ]}]
        }))
        .await;
    let ((status, error), most) = peak(f.run(&app, 100)).await;
    println!("100 texts of 1 MB, one after the other: {status}, at most {most} MB held");
    assert_eq!((status.as_str(), error.as_str()), ("completed", ""));
    assert!(most < 80, "{most} MB");

    // Steps side by side that together take more than a replica gives wait for each
    // other, also in a run that ends within its request.
    let app = f
        .published(json!({
            "inputs": [{"name": "files", "type": "json"}, {"name": "eight", "type": "json"}],
            "steps": [
                {"type": "for_each", "id": "texts", "items": "{{inputs.files}}", "steps": [
                    {"type": "code", "id": "read", "code": "return 'x'.repeat(1000000);"}
                ]},
                {"type": "for_each", "id": "sizes", "items": "{{inputs.eight}}", "concurrency": 8, "steps": [
                    {"type": "code", "id": "size", "code": "return steps.texts.length;"}
                ]}
            ]
        }))
        .await;
    let files: Vec<usize> = (0..18).collect();
    let path = format!("/api/apps/{app}/test");
    let (_, done) = f
        .call(
            "POST",
            &path,
            json!({"inputs": {"files": files, "eight": [1, 2, 3, 4, 5, 6, 7, 8]}}),
        )
        .await;
    assert_eq!(
        done["output"],
        json!([18, 18, 18, 18, 18, 18, 18, 18]),
        "{}",
        done["error"]
    );
}
