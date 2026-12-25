//! Knowledge end to end: a mock S3 store, a mock gateway with deterministic
//! embeddings and a scripted chat model, the background indexer, search, sharing and
//! cited answers. Requires a disposable DATABASE_URL with pgvector available. PDF cases
//! run when `pdftotext` (or OBLETH_CHAT_PDFTOTEXT) is available.
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{Request, StatusCode},
    response::{sse::Event, IntoResponse, Sse},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    gateway::Gateway,
    knowledge::{extract::Tools, Knowledge, ObjectStore, Prompts},
    router, AppState,
};
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

mod office;
use office::docx;

const ORIGIN: &str = "http://localhost:8085";
const PASSWORD: &str = "fixture-only-password-42";

type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;
type Seen = Arc<Mutex<Vec<Value>>>;

async fn put_object(State(o): State<Objects>, Path(key): Path<String>, body: Bytes) -> StatusCode {
    o.lock().unwrap().insert(key, body.to_vec());
    StatusCode::OK
}
async fn get_object(State(o): State<Objects>, Path(key): Path<String>) -> impl IntoResponse {
    match o.lock().unwrap().get(&key) {
        Some(bytes) => (StatusCode::OK, bytes.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchKey</Code></Error>",
        )
            .into_response(),
    }
}
async fn delete_object(State(o): State<Objects>, Path(key): Path<String>) -> StatusCode {
    o.lock().unwrap().remove(&key);
    StatusCode::NO_CONTENT
}

/// Bag-of-words vectors: texts sharing words are close. Wider than Chat stores, so the
/// cut to 1024 dimensions is exercised too.
fn embed(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; 1536];
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
    {
        let hash = word
            .to_lowercase()
            .bytes()
            .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
        v[(hash % 1024) as usize] += 1.0;
    }
    v
}

/// Words that make the embeddings fixture answer 503, with how many more times.
static REFUSE: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

async fn embeddings(State(seen): State<Seen>, Json(body): Json<Value>) -> axum::response::Response {
    let text = body["input"].to_string();
    if let Some(left) = REFUSE
        .lock()
        .unwrap()
        .iter_mut()
        .find(|(word, left)| *left > 0 && text.contains(word.as_str()))
        .map(|(_, left)| left)
    {
        *left -= 1;
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":{"message":"busy"}})),
        )
            .into_response();
    }
    seen.lock().unwrap().push(body.clone());
    let data: Vec<Value> = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, text)| json!({"index":i,"embedding":embed(text.as_str().unwrap())}))
        .collect();
    Json(json!({"data":data})).into_response()
}

/// First round: search the knowledge; then answer citing the first source.
async fn chat(State(seen): State<Seen>, Json(body): Json<Value>) -> axum::response::Response {
    seen.lock().unwrap().push(body.clone());
    // Like the real gateway, only its own model names are accepted; with Auto the
    // upstream reports its own name for the model it served.
    let model = body["model"].as_str().unwrap_or("").to_owned();
    if model != "auto" && model != "fixture-model" {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":{"message":format!("model '{model}' is not registered")}})),
        )
            .into_response();
    }
    let ev = move |mut v: Value| {
        if model == "auto" {
            v["model"] = json!("fixture-model-fp8");
        }
        Event::default().data(v.to_string())
    };
    let searched = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "tool");
    let offers = body["tools"].as_array().is_some_and(|t| {
        t.iter()
            .any(|t| t["function"]["name"] == "search_knowledge")
    });
    let last = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_owned();
    let saves = body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "save_item"));
    let asks = body["tools"]
        .as_array()
        .is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "ask_user"));
    let stream = async_stream::stream! {
        if asks && !searched && last.contains("Help me pick") {
            yield Ok::<_, Infallible>(ev(json!({"choices":[{"delta":{"content":"Let me ask rather than guess."}}]})));
            let args = json!({"questions":[{"header":"First task","question":"Which sounds most useful?","options":[{"label":"Find a lost thread","recommended":true},{"label":"Critique a document"}]}]});
            let calls = json!([{"index":0,"id":"call_ask","function":{"name":"ask_user","arguments":args.to_string()}}]);
            yield Ok(ev(json!({"choices":[{"delta":{"tool_calls":calls}}]})));
            yield Ok(ev(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})));
        } else if saves && !searched && last.contains("Remember") {
            let args = json!({"title":"tokens_per_second","kind":"code","language":"python","content":"def tokens_per_second(log):\n    return sum(r.out for r in log) / sum(r.decode for r in log)","tags":["#Benchmark","python"]});
            let calls = json!([{"index":0,"id":"call_save","function":{"name":"save_item","arguments":args.to_string()}}]);
            yield Ok::<_, Infallible>(ev(json!({"choices":[{"delta":{"tool_calls":calls}}]})));
            yield Ok(ev(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})));
        } else if offers && !searched && last.contains("Find") {
            let calls = json!([{"index":0,"id":"call_find","function":{"name":"search_knowledge","arguments":json!({"query":"throughput function"}).to_string()}}]);
            yield Ok::<_, Infallible>(ev(json!({"choices":[{"delta":{"tool_calls":calls}}]})));
            yield Ok(ev(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})));
        } else if offers && !searched && !last.contains("Remember") && !last.contains("Find") {
            let calls = json!([{"index":0,"id":"call_search","function":{"name":"search_knowledge","arguments":json!({"query":"Carnot engine efficiency limit"}).to_string()}}]);
            yield Ok::<_, Infallible>(ev(json!({"choices":[{"delta":{"tool_calls":calls}}]})));
            yield Ok(ev(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})));
        } else {
            yield Ok(ev(json!({"choices":[{"delta":{"content":"No engine beats the Carnot limit [1]."}}]})));
            yield Ok(ev(json!({"choices":[{"delta":{},"finish_reason":"stop"}]})));
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    Sse::new(stream).into_response()
}

struct Fixture {
    app: Router,
    objects: Objects,
    embedded: Seen,
    chats: Seen,
    store_url: String,
    /// The bucket, and the database, for the files worker's work.
    store: ObjectStore,
    pool: PgPool,
    _worker: CancellationToken,
}

fn tools() -> Tools {
    Tools::from_env()
}

fn pdf_available() -> bool {
    std::process::Command::new(tools().pdftotext)
        .arg("-v")
        .output()
        .is_ok_and(|o| o.status.success() || !o.stderr.is_empty())
}

async fn fixture(pool: PgPool) -> Fixture {
    let objects: Objects = Arc::default();
    let embedded: Seen = Arc::default();
    let chats: Seen = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mocks = Router::new()
        .route(
            "/bucket/{*key}",
            get(get_object)
                .put(put_object)
                .delete(delete_object)
                .with_state(objects.clone()),
        )
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({"data":[
                    {"id":"fixture-model"},
                    {"id":"fixture-embed","mode":"embedding"},
                    {"id":"fixture-embed-2","mode":"embedding"}
                ]}))
            }),
        )
        .route(
            "/v1/embeddings",
            post(embeddings).with_state(embedded.clone()),
        )
        .route("/v1/chat/completions", post(chat).with_state(chats.clone()));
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
    let store_url = format!("http://{address}");
    let store = ObjectStore::new(
        store_url.parse().unwrap(),
        "bucket".into(),
        "auto".into(),
        "fixture-key".into(),
        "fixture-secret".into(),
    );
    // As in main.rs: uploads are placed through the store's Files, which share
    // Knowledge's bucket.
    let files = obleth_chat::files::Files::new(pool.clone(), Some(store.clone()));
    let store_for_files = store.clone();
    let knowledge = Knowledge::new(
        pool.clone(),
        store,
        tools(),
        "fixture-embed".into(),
        4 * 1024 * 1024,
    )
    // Prefixes of short words, which the fixture's embeddings ignore.
    .with_prompts(Prompts {
        query: "q: ".into(),
        document: "d: ".into(),
    });
    let worker = CancellationToken::new();
    tokio::spawn(knowledge.clone().worker(gateway.clone(), worker.clone()));
    let mut state = AppState::new(auth, pool.clone(), Some(gateway), 4);
    state.store = state.store.with_files(files);
    state.followups_enabled = false;
    state.knowledge = Some(knowledge);
    Fixture {
        app: router(state, "branding".into()),
        objects,
        embedded,
        chats,
        store_url,
        store: store_for_files,
        pool,
        _worker: worker,
    }
}

type Session = (String, String);

fn req(
    method: &str,
    path: &str,
    body: Body,
    content_type: &str,
    session: &Session,
) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &session.0)
        .header("x-csrf-token", &session.1)
        .header("content-type", content_type)
        .body(body)
        .unwrap()
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    session: &Session,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(req(
            method,
            path,
            Body::from(body.to_string()),
            "application/json",
            session,
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn upload(
    app: &Router,
    collection: &str,
    name: &str,
    bytes: Vec<u8>,
    session: &Session,
) -> (StatusCode, Value) {
    let path = format!(
        "/api/knowledge/collections/{collection}/documents?name={}",
        url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>()
    );
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &path,
            Body::from(bytes),
            "application/octet-stream",
            session,
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(app: &Router, name: &str) -> Session {
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/auth/login",
            Body::from(json!({"username":name,"password":PASSWORD}).to_string()),
            "application/json",
            &(String::new(), String::new()),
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

/// Waits until every document in the collection has finished processing.
async fn settled(app: &Router, collection: &str, session: &Session) -> Vec<Value> {
    for _ in 0..150 {
        let (_, detail) = call(
            app,
            "GET",
            &format!("/api/knowledge/collections/{collection}"),
            Value::Null,
            session,
        )
        .await;
        let documents = detail["documents"].as_array().unwrap().clone();
        if documents
            .iter()
            .all(|d| !matches!(d["status"].as_str(), Some("queued" | "processing")))
        {
            return documents;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("documents never finished processing");
}

/// A minimal PDF with one text page per entry; an empty entry draws a line instead.
fn pdf(pages: &[&str]) -> Vec<u8> {
    pdf_with_bookmarks(pages, &[])
}

/// A minimal PDF with top-level bookmarks, each a title and the index of its page.
fn pdf_with_bookmarks(pages: &[&str], bookmarks: &[(&str, usize)]) -> Vec<u8> {
    let outlines = 4 + 2 * pages.len();
    let mut objects = vec![
        if bookmarks.is_empty() {
            "<< /Type /Catalog /Pages 2 0 R >>".to_string()
        } else {
            format!("<< /Type /Catalog /Pages 2 0 R /Outlines {outlines} 0 R >>")
        },
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            (0..pages.len())
                .map(|i| format!("{} 0 R", 4 + 2 * i))
                .collect::<Vec<_>>()
                .join(" "),
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for (i, text) in pages.iter().enumerate() {
        let content = if text.is_empty() {
            "0 0 m 300 300 l S".to_string()
        } else {
            let lines: Vec<String> = text
                .split(". ")
                .map(|line| {
                    format!(
                        "({}) Tj T*",
                        line.replace('\\', "\\\\")
                            .replace('(', "\\(")
                            .replace(')', "\\)")
                    )
                })
                .collect();
            format!("BT /F1 10 Tf 14 TL 40 760 Td {} ET", lines.join(" "))
        };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    if !bookmarks.is_empty() {
        let item = |j: usize| outlines + 1 + j;
        objects.push(format!(
            "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>",
            item(0),
            item(bookmarks.len() - 1),
            bookmarks.len()
        ));
        for (j, (title, page)) in bookmarks.iter().enumerate() {
            let mut entry = format!(
                "<< /Title ({title}) /Parent {outlines} 0 R /Dest [{} 0 R /XYZ 0 792 0]",
                4 + 2 * page
            );
            if j > 0 {
                entry.push_str(&format!(" /Prev {} 0 R", item(j - 1)));
            }
            if j + 1 < bookmarks.len() {
                entry.push_str(&format!(" /Next {} 0 R", item(j + 1)));
            }
            objects.push(entry + " >>");
        }
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![];
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

const NOTES: &str = "# Heat engines\n\nA Carnot engine is the most efficient engine possible between two reservoirs. Its efficiency limit is one minus the cold temperature over the hot temperature.\n\n# Entropy\n\nIn a free expansion the entropy of the gas rises even though no heat flows, because entropy is a state function.";

#[sqlx::test(migrations = "./migrations")]
async fn nothing_in_a_temporary_chat_is_saved_to_the_library(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Passing thought","model":"auto","temporary":true}),
        &admin,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let (status, body) = call(&f.app, "POST", "/api/saved", json!({"kind":"excerpt","title":"Kept","body":"From a temporary chat","sourceConversationId":id}), &admin).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (_, listed) = call(&f.app, "GET", "/api/saved", Value::Null, &admin).await;
    assert_eq!(listed["items"], json!([]));
}

/// A document of `n` passages; each begins with `{tag}{i:03}`.
fn long_document(tag: &str, n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| {
            format!(
                "{tag}{i:03} {}",
                "entropy rises in a free expansion ".repeat(40)
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
        .into_bytes()
}

/// The passage numbers embedded so far whose tag starts with `tag`, in order.
fn embedded_passages(f: &Fixture, tag: &str) -> Vec<usize> {
    f.embedded
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| b["input"].as_array().unwrap().clone())
        .filter_map(|t| {
            let text = t.as_str().unwrap().to_owned();
            let at = text.find(tag)? + tag.len();
            text[at..at + 3].parse().ok()
        })
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn indexing_rides_out_a_busy_gateway_and_resumes_where_it_stopped(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Long"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    // Busy once at the sixth batch: indexing goes on without starting again.
    REFUSE.lock().unwrap().push(("onceq085".into(), 1));
    let (status, _) = upload(
        &f.app,
        &collection,
        "once.txt",
        long_document("onceq", 120),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let documents = settled(&f.app, &collection, &admin).await;
    assert_eq!(documents[0]["status"], "ready", "{}", documents[0]);
    let once = embedded_passages(&f, "onceq");
    assert_eq!(once.iter().filter(|&&i| i == 0).count(), 1);
    assert_eq!(once.iter().filter(|&&i| i == 85).count(), 1);
    // Refused for good at the sixth batch: the document fails, and Retry embeds only
    // what is missing.
    REFUSE.lock().unwrap().push(("stuckq085".into(), u32::MAX));
    let (_, uploaded) = upload(
        &f.app,
        &collection,
        "stuck.txt",
        long_document("stuckq", 120),
        &admin,
    )
    .await;
    let id = uploaded["document"]["id"].as_str().unwrap().to_owned();
    let documents = settled(&f.app, &collection, &admin).await;
    let stuck = documents.iter().find(|d| d["id"] == id.as_str()).unwrap();
    assert_eq!(stuck["status"], "failed", "{stuck}");
    let before = embedded_passages(&f, "stuckq").len();
    for (word, left) in REFUSE.lock().unwrap().iter_mut() {
        if word == "stuckq085" {
            *left = 0;
        }
    }
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/knowledge/documents/{id}/retry"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let documents = settled(&f.app, &collection, &admin).await;
    let stuck = documents.iter().find(|d| d["id"] == id.as_str()).unwrap();
    assert_eq!(stuck["status"], "ready", "{stuck}");
    let again = &embedded_passages(&f, "stuckq")[before..];
    assert!(again.iter().all(|&i| i >= 80), "{again:?}");
    assert!(again.contains(&80) && again.contains(&119), "{again:?}");
    let stored: Vec<i32> = sqlx::query_scalar(
        "SELECT ordinal FROM knowledge_passages WHERE document_id=$1::uuid ORDER BY ordinal",
    )
    .bind(&id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (0..120).collect::<Vec<i32>>());
}

#[sqlx::test(migrations = "./migrations")]
async fn a_retry_still_queued_when_the_model_changes_embeds_every_passage_again(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Long"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    // Fails at the sixth batch, after 80 passages are stored with the first model.
    REFUSE.lock().unwrap().push(("driftq085".into(), u32::MAX));
    let (_, uploaded) = upload(
        &f.app,
        &collection,
        "drift.txt",
        long_document("driftq", 120),
        &admin,
    )
    .await;
    let id = uploaded["document"]["id"].as_str().unwrap().to_owned();
    let documents = settled(&f.app, &collection, &admin).await;
    let drift = documents.iter().find(|d| d["id"] == id.as_str()).unwrap();
    assert_eq!(drift["status"], "failed", "{drift}");
    for (word, left) in REFUSE.lock().unwrap().iter_mut() {
        if word == "driftq085" {
            *left = 0;
        }
    }
    // Retried, but not yet picked up, when the model changes.
    sqlx::query(
        "UPDATE knowledge_documents SET status='queued', attempts=0, error=NULL WHERE id=$1::uuid",
    )
    .bind(&id)
    .execute(&pool)
    .await
    .unwrap();
    let before = f.embedded.lock().unwrap().len();
    let (status, changed) = call(
        &f.app,
        "PATCH",
        "/api/admin/knowledge/embedding",
        json!({"model":"fixture-embed-2"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let documents = settled(&f.app, &collection, &admin).await;
    let drift = documents.iter().find(|d| d["id"] == id.as_str()).unwrap();
    assert_eq!(drift["status"], "ready", "{drift}");
    let mut again: Vec<usize> = f.embedded.lock().unwrap()[before..]
        .iter()
        .filter(|b| b["model"] == "fixture-embed-2")
        .flat_map(|b| b["input"].as_array().unwrap().clone())
        .filter_map(|t| {
            let text = t.as_str()?;
            let at = text.find("driftq")? + "driftq".len();
            text[at..at + 3].parse().ok()
        })
        .collect();
    again.sort_unstable();
    again.dedup();
    assert_eq!(again, (0..120).collect::<Vec<usize>>());
}

#[sqlx::test(migrations = "./migrations")]
async fn an_upload_wakes_the_idle_worker(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Quick"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    // The worker has found nothing to do and waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = std::time::Instant::now();
    upload(
        &f.app,
        &collection,
        "notes.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    let documents = settled(&f.app, &collection, &admin).await;
    assert_eq!(documents[0]["status"], "ready");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn documents_are_indexed_searched_and_shared_only_as_allowed(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (status, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Thermodynamics"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();

    let (status, _) = upload(
        &f.app,
        &collection,
        "notes.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, refused) = upload(&f.app, &collection, "photo.jpg", vec![1, 2, 3], &admin).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let with_pdf = pdf_available();
    if with_pdf {
        let lecture = pdf(&[
            "Lecture seven covers the second law of thermodynamics. Heat flows from hot to cold on its own. This page introduces reservoirs and cycles in detail",
            "Refrigerators move heat from a cold reservoir to a hot one by doing work. Their coefficient of performance can exceed one. This is the second page of the lecture",
        ]);
        assert_eq!(
            upload(&f.app, &collection, "Lecture 07.pdf", lecture, &admin)
                .await
                .0,
            StatusCode::CREATED
        );
        assert_eq!(
            upload(&f.app, &collection, "scan.pdf", pdf(&["", ""]), &admin)
                .await
                .0,
            StatusCode::CREATED
        );
    }
    let documents = settled(&f.app, &collection, &admin).await;
    let by_name = |name: &str| {
        documents
            .iter()
            .find(|d| d["name"] == name)
            .unwrap()
            .clone()
    };
    let notes = by_name("notes.md");
    assert_eq!(notes["status"], "ready", "{notes}");
    assert!(notes["passages"].as_i64().unwrap() >= 1);
    assert!(f
        .embedded
        .lock()
        .unwrap()
        .iter()
        .all(|b| b["model"] == "fixture-embed"));
    if with_pdf {
        let lecture = by_name("Lecture 07.pdf");
        assert_eq!(lecture["status"], "ready", "{lecture}");
        assert_eq!(lecture["pages"], 2);
        assert_eq!(by_name("scan.pdf")["status"], "needs_ocr");
        let (_, found) = call(&f.app, "POST", "/api/knowledge/search", json!({"query":"refrigerators coefficient of performance","collectionIds":[collection]}), &admin).await;
        let top = &found["results"][0];
        assert_eq!(top["name"], "Lecture 07.pdf", "{found}");
        assert_eq!(top["page"], 2);
    }

    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"Carnot efficiency limit","collectionIds":[collection]}),
        &admin,
    )
    .await;
    // Passages and searches reach the model with their prefixes.
    let inputs: Vec<String> = f
        .embedded
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| b["input"].as_array().unwrap().clone())
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(inputs.iter().any(|i| i.starts_with("d: ")), "{inputs:?}");
    assert!(inputs.iter().any(|i| i.starts_with("q: ")), "{inputs:?}");
    assert!(inputs
        .iter()
        .all(|i| i.starts_with("d: ") || i.starts_with("q: ")));
    let top = &found["results"][0];
    assert_eq!(top["name"], "notes.md", "{found}");
    assert!(top["excerpt"].as_str().unwrap().contains("Carnot"));
    assert_eq!(top["matched"], "meaning + words");

    // Chat sends the original itself, under its own name, whatever the S3 service makes
    // of a link's asked-for name.
    let response = f
        .app
        .clone()
        .oneshot(req(
            "GET",
            &format!(
                "/api/knowledge/documents/{}/file",
                notes["id"].as_str().unwrap()
            ),
            Body::empty(),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .ends_with("filename*=UTF-8''notes.md"),
        "{:?}",
        response.headers()
    );

    // Someone else sees nothing of a personal collection.
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"student","password":PASSWORD,"displayName":"Student","role":"user"}),
        &admin,
    )
    .await;
    assert!(status.is_success());
    let student = login(&f.app, "student").await;
    let (_, listed) = call(
        &f.app,
        "GET",
        "/api/knowledge/collections",
        Value::Null,
        &student,
    )
    .await;
    assert!(listed["collections"].as_array().unwrap().is_empty());
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/knowledge/collections/{collection}"),
            Value::Null,
            &student
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"Carnot","collectionIds":[collection]}),
        &student,
    )
    .await;
    assert!(found["results"].as_array().unwrap().is_empty());
    let response = f
        .app
        .clone()
        .oneshot(req(
            "GET",
            &format!(
                "/api/knowledge/documents/{}/file",
                notes["id"].as_str().unwrap()
            ),
            Body::empty(),
            "application/json",
            &student,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // A student cannot share with everyone; an administrator can.
    let (_, own) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Mine"}),
        &student,
    )
    .await;
    let own = own["collection"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &format!("/api/knowledge/collections/{own}"),
            json!({"scope":"everyone"}),
            &student
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &format!("/api/knowledge/collections/{collection}"),
            json!({"scope":"everyone"}),
            &admin
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, listed) = call(
        &f.app,
        "GET",
        "/api/knowledge/collections",
        Value::Null,
        &student,
    )
    .await;
    let shared = listed["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == collection.as_str())
        .unwrap()
        .clone();
    assert_eq!(shared["mine"], false);
    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"Carnot","collectionIds":[collection]}),
        &student,
    )
    .await;
    assert!(!found["results"].as_array().unwrap().is_empty());
    // Shared is read only.
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/knowledge/documents/{}", notes["id"].as_str().unwrap()),
            Value::Null,
            &student
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        upload(
            &f.app,
            &collection,
            "more.md",
            b"more text here".to_vec(),
            &student
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // Deleting a document removes its file from storage.
    let stored = f.objects.lock().unwrap().len();
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/knowledge/documents/{}", notes["id"].as_str().unwrap()),
            Value::Null,
            &admin
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    // The files worker's pass.
    obleth_chat::files::empty_trash(&f.pool, &f.store).await;
    assert_eq!(f.objects.lock().unwrap().len(), stored - 1);
    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"Carnot efficiency limit","collectionIds":[collection]}),
        &admin,
    )
    .await;
    assert!(found["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["name"] != "notes.md"));
}

#[sqlx::test(migrations = "./migrations")]
async fn uploaded_files_never_open_as_active_content(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Pages"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    let page = b"<html><body><script>alert(document.domain)</script>Phishing page</body></html>";
    // Whatever type the uploader sends, web pages, text and SVG-typed text are stored
    // and served as plain-text downloads; only PDFs open in place.
    for (name, sent) in [
        ("page.html", "text/html"),
        ("notes.txt", "text/html"),
        ("drawing.txt", "image/svg+xml; x=json"),
    ] {
        let response = f
            .app
            .clone()
            .oneshot(req(
                "POST",
                &format!("/api/knowledge/collections/{collection}/documents?name={name}"),
                Body::from(page.to_vec()),
                sent,
                &admin,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED, "{name}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            document["document"]["mimeType"], "text/plain; charset=utf-8",
            "{name}"
        );
        let response = f
            .app
            .clone()
            .oneshot(req(
                "GET",
                &format!(
                    "/api/knowledge/documents/{}/file",
                    document["document"]["id"].as_str().unwrap()
                ),
                Body::empty(),
                "application/json",
                &admin,
            ))
            .await
            .unwrap();
        // Sent by Chat as a plain-text download under its own name, never as the
        // bucket's object, whose name and type some S3 services will not change.
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let headers = response.headers().clone();
        assert_eq!(
            headers["content-type"], "text/plain; charset=utf-8",
            "{name}"
        );
        let disposition = headers["content-disposition"].to_str().unwrap();
        assert!(
            disposition.starts_with("attachment;")
                && disposition.ends_with(&format!("filename*=UTF-8''{name}")),
            "{disposition}"
        );
        assert_eq!(
            headers["content-security-policy"],
            "sandbox; default-src 'none'"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], &page[..], "{name}");
    }
    // A PDF opens in place, sent by Chat: the bucket's address never reaches the browser.
    let pdf_bytes = pdf(&["Carnot"]);
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/knowledge/collections/{collection}/documents?name=paper.pdf"),
            Body::from(pdf_bytes.clone()),
            "application/pdf",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let paper: Value = serde_json::from_slice(&bytes).unwrap();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "GET",
            &format!(
                "/api/knowledge/documents/{}/file",
                paper["document"]["id"].as_str().unwrap()
            ),
            Body::empty(),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers["content-type"], "application/pdf");
    let disposition = headers["content-disposition"].to_str().unwrap();
    assert!(
        disposition.starts_with("inline;") && disposition.ends_with("filename*=UTF-8''paper.pdf"),
        "{disposition}"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    for value in headers.values() {
        assert!(
            !value.to_str().unwrap_or("").contains(&f.store_url),
            "{value:?} names the bucket"
        );
    }
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], &pdf_bytes[..]);
    // A page an earlier version stored as HTML may carry that type in storage too, so
    // Chat sends it itself, as a plain-text download, instead of linking to storage.
    let legacy: String = sqlx::query_scalar(
        "UPDATE knowledge_documents SET mime_type='text/html; charset=utf-8' WHERE name='page.html' RETURNING id::text",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "GET",
            &format!("/api/knowledge/documents/{legacy}/file"),
            Body::empty(),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert!(headers["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("attachment;"));
    assert_eq!(
        headers["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], &page[..]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_chat_with_a_collection_cites_its_passages(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Thermodynamics"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    upload(
        &f.app,
        &collection,
        "notes.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    settled(&f.app, &collection, &admin).await;

    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Engines","model":"fixture-model"}),
        &admin,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let (status, set) = call(
        &f.app,
        "PUT",
        &format!("/api/conversations/{id}/knowledge"),
        json!({"collectionIds":[collection]}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(set["collectionIds"], json!([collection]));
    let response = f.app.clone().oneshot(req("POST", &format!("/api/conversations/{id}/messages"), Body::from(json!({"content":"What limits the efficiency of a Carnot engine?","model":"fixture-model"}).to_string()), "application/json", &admin)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let streamed = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(streamed.contains("\"kind\":\"sources\""), "{streamed}");

    let first = f.chats.lock().unwrap()[0].clone();
    let system = first["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("# From the person's documents") && system.contains("[1] notes.md"),
        "{system}"
    );
    assert!(first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "search_knowledge"));
    let second = f.chats.lock().unwrap()[1].clone();
    let tool = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    // The search finds the passage already in the prompt, and says so instead of repeating it.
    assert!(
        tool["content"]
            .as_str()
            .unwrap()
            .starts_with("No new passages: this search found only [1]"),
        "{tool}"
    );

    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    let reply = detail["conversation"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "assistant")
        .unwrap()
        .clone();
    assert_eq!(reply["content"], "No engine beats the Carnot limit [1].");
    let activity = reply["activity"].as_array().unwrap();
    let sources = activity.iter().find(|e| e["kind"] == "sources").unwrap();
    assert_eq!(sources["items"][0]["n"], 1);
    assert_eq!(sources["items"][0]["name"], "notes.md");
    assert_eq!(sources["queries"].as_array().unwrap().len(), 2);
    assert!(activity.iter().any(|e| e["tool"] == "search_knowledge"
        && e["status"] == "completed"
        && e["kind"].is_null()));
    // Removed collections are no longer searched.
    call(
        &f.app,
        "DELETE",
        &format!("/api/knowledge/collections/{collection}"),
        Value::Null,
        &admin,
    )
    .await;
    let (_, set) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}/knowledge"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(set["collectionIds"], json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_notebook_chat_answers_only_from_the_ticked_sources(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, project) = call(
        &f.app,
        "POST",
        "/api/projects",
        json!({"name":"Engines"}),
        &admin,
    )
    .await;
    let project = project["project"]["id"].as_str().unwrap().to_owned();
    let notebook = format!("/api/projects/{project}/notebook");
    // Add makes the project a collection for its sources, once.
    let (status, made) = call(
        &f.app,
        "POST",
        &format!("{notebook}/collection"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let collection = made["collectionId"].as_str().unwrap().to_owned();
    let (_, again) = call(
        &f.app,
        "POST",
        &format!("{notebook}/collection"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(again["collectionId"], made["collectionId"]);
    upload(
        &f.app,
        &collection,
        "engines.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    // Matches the question too, so only the tick keeps it out.
    let kitchen = "# Kitchen\n\nThe Carnot engine efficiency limit of a toaster is a kitchen joke about heat and bread.";
    upload(
        &f.app,
        &collection,
        "kitchen.md",
        kitchen.as_bytes().to_vec(),
        &admin,
    )
    .await;
    let documents = settled(&f.app, &collection, &admin).await;
    let id_of = |name: &str| {
        documents.iter().find(|d| d["name"] == name).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (engines, toaster) = (id_of("engines.md"), id_of("kitchen.md"));

    // The first visit ticks every source; no Notebook model, so no meter.
    let (status, n) = call(&f.app, "GET", &notebook, Value::Null, &admin).await;
    assert_eq!(status, StatusCode::OK, "{n}");
    assert_eq!(
        (n["ticked"].as_i64(), n["total"].as_i64()),
        (Some(2), Some(2))
    );
    assert_eq!(n["model"]["set"], false);
    assert!(n["meter"].is_null());
    assert!(n["chatId"].is_null());
    let (_, n) = call(
        &f.app,
        "PUT",
        &format!("{notebook}/sources"),
        json!({"documentIds":[toaster],"ticked":false}),
        &admin,
    )
    .await;
    assert_eq!(n["ticked"], 1);

    let (status, chat) = call(
        &f.app,
        "POST",
        &format!("{notebook}/chat"),
        json!({"model":"fixture-model"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{chat}");
    let id = chat["chatId"].as_str().unwrap().to_owned();
    assert_eq!(chat["onlySources"], true);
    let (_, n) = call(&f.app, "GET", &notebook, Value::Null, &admin).await;
    assert_eq!(n["chatId"], json!(id));
    let ask = |content: &'static str| {
        let (app, admin, id) = (f.app.clone(), admin.clone(), id.clone());
        async move {
            let response = app
                .oneshot(req(
                    "POST",
                    &format!("/api/conversations/{id}/messages"),
                    Body::from(json!({"content":content,"model":"fixture-model"}).to_string()),
                    "application/json",
                    &admin,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body().collect().await.unwrap();
        }
    };
    ask("What limits the efficiency of a Carnot engine?").await;
    let requests = f.chats.lock().unwrap().clone();
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("# The ticked sources"), "{system}");
    assert!(
        system.contains("Answer only from these passages"),
        "{system}"
    );
    assert!(system.contains("[1] engines.md"), "{system}");
    assert!(!system.contains("kitchen"), "{system}");
    // The model's own search keeps to the ticked source too.
    let tool = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    assert!(
        !tool["content"].as_str().unwrap().contains("kitchen"),
        "{tool}"
    );
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    let reply = detail["conversation"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "assistant")
        .unwrap()
        .clone();
    let sources = reply["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "sources")
        .unwrap()
        .clone();
    assert!(sources["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["documentId"] == json!(engines)));

    // Off, the model may answer from general knowledge after saying so.
    let (status, _) = call(
        &f.app,
        "PUT",
        &format!("/api/conversations/{id}/notebook"),
        json!({"onlySources":false}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    ask("And what about entropy in a free expansion?").await;
    let requests = f.chats.lock().unwrap().clone();
    let system = requests[2]["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("before answering from general knowledge"),
        "{system}"
    );

    // Someone outside the project can neither read the notebook nor tick its sources,
    // nor change the chat.
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"jen","password":PASSWORD,"displayName":"Jen","role":"user"}),
        &admin,
    )
    .await;
    let jen = login(&f.app, "jen").await;
    let (status, _) = call(&f.app, "GET", &notebook, Value::Null, &jen).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &f.app,
        "PUT",
        &format!("{notebook}/sources"),
        json!({"documentIds":[engines],"ticked":true}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &f.app,
        "PUT",
        &format!("/api/conversations/{id}/notebook"),
        json!({"onlySources":true}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("{notebook}/collection"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn saved_items_are_kept_found_and_private(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    // Saved by hand, with tags cleaned.
    let (status, made) = call(&f.app, "POST", "/api/saved", json!({"kind":"link","title":"Gaudi tuning guide","url":"https://example.com/gaudi","body":"Batch sizes and HBM","tags":["#Research","gaudi"]}), &admin).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["item"]["tags"], json!(["research", "gaudi"]));
    assert_eq!(made["item"]["indexed"], true);
    assert_eq!(
        call(
            &f.app,
            "POST",
            "/api/saved",
            json!({"kind":"link","title":"x","url":"javascript:alert(1)"}),
            &admin
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    // "Remember this" in a chat: the model saves it, linked to the chat.
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Bench","model":"auto"}),
        &admin,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            Body::from(
                json!({"content":"Remember the throughput function","model":"auto"}).to_string(),
            ),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body().collect().await.unwrap();
    let (_, listed) = call(&f.app, "GET", "/api/saved?kind=code", Value::Null, &admin).await;
    let item = listed["items"][0].clone();
    assert_eq!(item["title"], "tokens_per_second", "{listed}");
    assert_eq!(item["tags"], json!(["benchmark", "python"]));
    assert_eq!(item["source"]["conversationId"], id.as_str());
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    let reply = detail["conversation"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "assistant")
        .unwrap()
        .clone();
    let card = reply["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "saved")
        .unwrap()
        .clone();
    assert_eq!(card["savedId"], item["id"]);
    assert!(
        !reply["activity"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "sources"),
        "no collections, no Sources card"
    );
    let (_, tagged) = call(
        &f.app,
        "GET",
        "/api/saved?tag=research",
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(tagged["items"].as_array().unwrap().len(), 1);
    assert!(tagged["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["tag"] == "python" && t["count"] == 1));

    // A later chat finds it.
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Later","model":"auto"}),
        &admin,
    )
    .await;
    let later = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{later}/messages"),
            Body::from(
                json!({"content":"Find what I saved about throughput","model":"auto"}).to_string(),
            ),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    let last = f.chats.lock().unwrap().last().unwrap().clone();
    // The upstream said fixture-model-fp8; the tool round asks for the gateway's name.
    assert_eq!(last["model"], "fixture-model");
    let tool = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .clone();
    assert!(
        tool["content"]
            .as_str()
            .unwrap()
            .contains("saved: tokens_per_second"),
        "{tool}"
    );
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{later}"),
        Value::Null,
        &admin,
    )
    .await;
    let reply = detail["conversation"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "assistant")
        .unwrap()
        .clone();
    let sources = reply["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "sources")
        .unwrap()
        .clone();
    assert_eq!(sources["items"][0]["saved"], true);
    assert_eq!(sources["collections"], json!(["your saved items"]));
    assert_eq!(reply["settings"]["model"], "fixture-model", "{reply}");

    // Someone else sees none of it.
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"other","password":PASSWORD,"displayName":"Other","role":"user"}),
        &admin,
    )
    .await;
    let other = login(&f.app, "other").await;
    let (_, theirs) = call(&f.app, "GET", "/api/saved", Value::Null, &other).await;
    assert!(theirs["items"].as_array().unwrap().is_empty());
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/saved/{}", item["id"].as_str().unwrap()),
            Value::Null,
            &other
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/saved/{}", item["id"].as_str().unwrap()),
            Value::Null,
            &other
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // Undo deletes it.
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/saved/{}", item["id"].as_str().unwrap()),
            Value::Null,
            &admin
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn library_edits_keep_the_address_and_a_search_filters_before_it_pages(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (status, made) = call(
        &f.app,
        "POST",
        "/api/saved",
        json!({"kind":"link","title":"Guide","url":"https://example.com/old"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let path = format!("/api/saved/{}", made["item"]["id"].as_str().unwrap());
    // An edited address is saved; a bad one is refused.
    let (status, edited) = call(
        &f.app,
        "PATCH",
        &path,
        json!({"kind":"link","title":"Guide","url":"https://example.com/new"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["item"]["url"], "https://example.com/new");
    let (status, _) = call(
        &f.app,
        "PATCH",
        &path,
        json!({"url":"javascript:alert(1)"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Made a note, it keeps no address.
    let (_, note) = call(
        &f.app,
        "PATCH",
        &path,
        json!({"kind":"note","title":"Guide"}),
        &admin,
    )
    .await;
    assert_eq!(note["item"]["url"], Value::Null);

    // Many notes and one code item on throughput: the code item is found when the
    // search asks for code, however many notes rank above it.
    for n in 0..8 {
        let (status, _) = call(&f.app, "POST", "/api/saved", json!({"kind":"note","title":format!("Throughput note {n}"),"body":"throughput throughput throughput"}), &admin).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/saved",
        json!({"kind":"code","title":"tps","body":"def throughput(): pass","language":"python"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, code) = call(
        &f.app,
        "GET",
        "/api/saved?q=throughput&kind=code&limit=1",
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(code["items"].as_array().map(Vec::len), Some(1), "{code}");
    assert_eq!(code["items"][0]["kind"], "code");
    assert_eq!(code["more"], false);
    // The list takes a page size, as Show more asks for.
    let (_, listed) = call(&f.app, "GET", "/api/saved?limit=2", Value::Null, &admin).await;
    assert_eq!(
        listed["items"].as_array().map(Vec::len),
        Some(2),
        "{listed}"
    );
    assert_eq!(listed["more"], true);
    // A search pages like the list.
    let (_, first) = call(
        &f.app,
        "GET",
        "/api/saved?q=throughput&kind=note&limit=3",
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(
        (
            first["items"].as_array().unwrap().len(),
            first["more"].clone()
        ),
        (3, json!(true)),
        "{first}"
    );
    let (_, next) = call(
        &f.app,
        "GET",
        "/api/saved?q=throughput&kind=note&limit=3&offset=3",
        Value::Null,
        &admin,
    )
    .await;
    let titles = |page: &Value| -> Vec<String> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(next["items"].as_array().unwrap().len(), 3);
    assert!(titles(&next).iter().all(|t| !titles(&first).contains(t)));
}

#[sqlx::test(migrations = "./migrations")]
async fn pinning_an_item_keeps_an_edit_that_lands_meanwhile(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (status, made) = call(
        &f.app,
        "POST",
        "/api/saved",
        json!({"kind":"note","title":"HBM notes","body":"first draft"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id: uuid::Uuid = made["item"]["id"].as_str().unwrap().parse().unwrap();

    // An edit holds the row while the pin arrives; it commits only once the pin waits.
    let mut edit = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM saved_items WHERE id=$1 FOR UPDATE")
        .bind(id)
        .execute(&mut *edit)
        .await
        .unwrap();
    let pin = tokio::spawn({
        let (app, admin) = (f.app.clone(), admin.clone());
        async move {
            call(
                &app,
                "PATCH",
                &format!("/api/saved/{id}"),
                json!({"pinned":true}),
                &admin,
            )
            .await
        }
    });
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sqlx::query("UPDATE saved_items SET body='second draft', embedding=NULL WHERE id=$1")
        .bind(id)
        .execute(&mut *edit)
        .await
        .unwrap();
    edit.commit().await.unwrap();

    let (status, pinned) = pin.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["item"]["pinned"], true);
    assert_eq!(pinned["item"]["body"], "second draft");
    let (_, read) = call(
        &f.app,
        "GET",
        &format!("/api/saved/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(read["item"]["body"], "second draft");
    assert_eq!(read["item"]["pinned"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn projects_give_their_chats_instructions_collections_and_saved_items(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"jen","password":PASSWORD,"displayName":"Jen","role":"user"}),
        &admin,
    )
    .await;
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"outsider","password":PASSWORD,"displayName":"Out","role":"user"}),
        &admin,
    )
    .await;
    let jen = login(&f.app, "jen").await;
    let outsider = login(&f.app, "outsider").await;
    let (_, me) = call(&f.app, "GET", "/api/session", Value::Null, &jen).await;
    let jen_id = me["user"]["id"].as_str().unwrap().to_owned();
    let (_, me) = call(&f.app, "GET", "/api/session", Value::Null, &admin).await;
    let admin_id = me["user"]["id"].as_str().unwrap().to_owned();
    let (_, group) = call(
        &f.app,
        "POST",
        "/api/admin/groups",
        json!({"name":"HPC lab"}),
        &admin,
    )
    .await;
    let group = group["group"]["id"].as_str().unwrap().to_owned();
    for user in [&jen_id, &admin_id] {
        assert!(call(
            &f.app,
            "PUT",
            &format!("/api/admin/groups/{group}/members/{user}"),
            Value::Null,
            &admin
        )
        .await
        .0
        .is_success());
    }

    // A personal collection used by the project, and the project shared with the group.
    let (_, made) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Run logs"}),
        &admin,
    )
    .await;
    let collection = made["collection"]["id"].as_str().unwrap().to_owned();
    upload(
        &f.app,
        &collection,
        "notes.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    settled(&f.app, &collection, &admin).await;
    let (status, project) = call(&f.app, "POST", "/api/projects", json!({"name":"Gaudi benchmarks","instructions":"Always report tokens per second.","scope":"group","groupId":group}), &admin).await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project = project["project"]["id"].as_str().unwrap().to_owned();
    let (_, set) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/collections"),
        json!({"collectionIds":[collection]}),
        &admin,
    )
    .await;
    assert_eq!(set["collectionIds"], json!([collection]));
    let (status, _) = call(&f.app, "POST", "/api/saved", json!({"kind":"note","title":"HBM limits batch size","body":"Flattens past 32","projectId":project}), &admin).await;
    assert_eq!(status, StatusCode::CREATED);

    // Jen sees the project and its saved item, but cannot change either.
    let (_, listed) = call(&f.app, "GET", "/api/projects", Value::Null, &jen).await;
    assert_eq!(listed["projects"][0]["mine"], false);
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(detail["saved"][0]["title"], "HBM limits batch size");
    assert_eq!(detail["collections"][0]["name"], "Run logs");
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &format!("/api/projects/{project}"),
            json!({"name":"Mine now"}),
            &jen
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let item = detail["saved"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &format!("/api/saved/{item}"),
            json!({"title":"x"}),
            &jen
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    // Someone outside the group sees none of it.
    let (_, theirs) = call(&f.app, "GET", "/api/projects", Value::Null, &outsider).await;
    assert!(theirs["projects"].as_array().unwrap().is_empty());
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/saved/{item}"),
            Value::Null,
            &outsider
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Jen's chat in the project gets its instructions and searches its collection.
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Engines","model":"fixture-model"}),
        &jen,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let (status, placed) = call(
        &f.app,
        "PUT",
        &format!("/api/conversations/{id}/project"),
        json!({"projectId":project}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{placed}");
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            Body::from(
                json!({"content":"What limits a Carnot engine?","model":"fixture-model"})
                    .to_string(),
            ),
            "application/json",
            &jen,
        ))
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    let first = f
        .chats
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|c| c["messages"][1]["content"] == "What limits a Carnot engine?")
        .unwrap()
        .clone();
    let system = first["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("# Project: Gaudi benchmarks")
            && system.contains("Always report tokens per second."),
        "{system}"
    );
    assert!(system.contains("[1] notes.md"), "{system}");
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(detail["chats"][0]["id"], id.as_str());
    let (_, admins) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}"),
        Value::Null,
        &admin,
    )
    .await;
    assert!(
        admins["chats"].as_array().unwrap().is_empty(),
        "each person's chats stay theirs"
    );

    // The Groups page shows Jen the group, its people and what it shares; not outsiders.
    let (_, groups) = call(&f.app, "GET", "/api/groups", Value::Null, &jen).await;
    assert_eq!(groups["groups"][0]["name"], "HPC lab");
    assert_eq!(groups["groups"][0]["members"], 2);
    assert_eq!(groups["groups"][0]["projects"], 1);
    assert_eq!(groups["canManage"], false);
    let (_, shown) = call(
        &f.app,
        "GET",
        &format!("/api/groups/{group}"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(shown["projects"][0]["name"], "Gaudi benchmarks");
    assert_eq!(shown["projects"][0]["saved"], 1);
    assert_eq!(shown["members"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/groups/{group}"),
            Value::Null,
            &outsider
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Leaving the group ends access; deleting the project keeps the chat.
    call(
        &f.app,
        "DELETE",
        &format!("/api/admin/groups/{group}/members/{jen_id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/projects/{project}"),
            Value::Null,
            &jen
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/projects/{project}"),
            Value::Null,
            &admin
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/conversations/{id}"),
            Value::Null,
            &jen
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_project_shares_only_what_its_owner_may_share(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let mut ids = Vec::new();
    for name in ["jen", "kim"] {
        call(
            &f.app,
            "POST",
            "/api/admin/users",
            json!({"username":name,"password":PASSWORD,"displayName":name,"role":"user"}),
            &admin,
        )
        .await;
        let session = login(&f.app, name).await;
        let (_, me) = call(&f.app, "GET", "/api/session", Value::Null, &session).await;
        ids.push((session, me["user"]["id"].as_str().unwrap().to_owned()));
    }
    let (_, me) = call(&f.app, "GET", "/api/session", Value::Null, &admin).await;
    let admin_id = me["user"]["id"].as_str().unwrap().to_owned();
    let [(jen, jen_id), (kim, kim_id)] = <[_; 2]>::try_from(ids).ok().unwrap();
    let group = |name: &'static str, members: Vec<String>| {
        let app = f.app.clone();
        let admin = admin.clone();
        async move {
            let (_, made) = call(
                &app,
                "POST",
                "/api/admin/groups",
                json!({"name":name}),
                &admin,
            )
            .await;
            let id = made["group"]["id"].as_str().unwrap().to_owned();
            for user in members {
                call(
                    &app,
                    "PUT",
                    &format!("/api/admin/groups/{id}/members/{user}"),
                    Value::Null,
                    &admin,
                )
                .await;
            }
            id
        }
    };
    // Lab: Jen and Kim. Staff: Jen and the administrator.
    let lab = group("Lab", vec![jen_id.clone(), kim_id.clone()]).await;
    let staff = group("Staff", vec![jen_id.clone(), admin_id.clone()]).await;
    let collection = |body: Value, who: Session| {
        let app = f.app.clone();
        async move {
            let (_, made) = call(&app, "POST", "/api/knowledge/collections", body, &who).await;
            made["collection"]["id"].as_str().unwrap().to_owned()
        }
    };
    let answers = collection(
        json!({"name":"Exam answers","scope":"group","groupId":staff}),
        admin.clone(),
    )
    .await;
    let notes = collection(json!({"name":"Jen's notes"}), jen.clone()).await;

    // Jen shares a project with the lab and attaches both; she can open both.
    let (_, project) = call(
        &f.app,
        "POST",
        "/api/projects",
        json!({"name":"Lab work","scope":"group","groupId":lab}),
        &jen,
    )
    .await;
    let project = project["project"]["id"].as_str().unwrap().to_owned();
    let (_, set) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/collections"),
        json!({"collectionIds":[answers, notes]}),
        &jen,
    )
    .await;
    assert_eq!(set["collectionIds"].as_array().unwrap().len(), 2);

    // Kim gets Jen's own collection through the project, never the staff one.
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}"),
        Value::Null,
        &kim,
    )
    .await;
    let names: Vec<&str> = detail["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Jen's notes"]);
    for (id, want) in [(&notes, StatusCode::OK), (&answers, StatusCode::NOT_FOUND)] {
        let (status, _) = call(
            &f.app,
            "GET",
            &format!("/api/knowledge/collections/{id}"),
            Value::Null,
            &kim,
        )
        .await;
        assert_eq!(status, want);
    }

    // Kim saves into the project; Jen, the owner, can take it out of the project.
    let (_, saved) = call(
        &f.app,
        "POST",
        "/api/saved",
        json!({"kind":"note","title":"Kim's idea","body":"Try it","projectId":project}),
        &kim,
    )
    .await;
    let item = saved["item"]["id"].as_str().unwrap().to_owned();
    let (_, seen) = call(
        &f.app,
        "GET",
        &format!("/api/saved/{item}"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(seen["item"]["ownerName"], "kim");
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/projects/{project}/saved/{item}"),
            Value::Null,
            &kim
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/projects/{project}/saved/{item}"),
            Value::Null,
            &jen
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (status, kept) = call(
        &f.app,
        "GET",
        &format!("/api/saved/{item}"),
        Value::Null,
        &kim,
    )
    .await;
    assert_eq!(
        (status, kept["item"]["projectId"].clone()),
        (StatusCode::OK, Value::Null)
    );

    // After Jen leaves the lab, saving her project keeps it shared there, but she
    // cannot share something new with it.
    call(
        &f.app,
        "DELETE",
        &format!("/api/admin/groups/{lab}/members/{jen_id}"),
        Value::Null,
        &admin,
    )
    .await;
    let (status, renamed) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}"),
        json!({"name":"Lab work 2","scope":"group","groupId":lab}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["project"]["groupId"], lab.as_str());
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/projects",
        json!({"name":"Another","scope":"group","groupId":lab}),
        &jen,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Administrators see every group, and may share with one they are not in.
    let (_, all) = call(&f.app, "GET", "/api/groups", Value::Null, &admin).await;
    let rows = all["groups"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .any(|g| g["id"] == lab.as_str() && g["member"] == false));
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/groups/{lab}"),
            Value::Null,
            &admin
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/projects",
        json!({"name":"Admin's","scope":"group","groupId":lab}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Deleting the lab un-shares what it held.
    assert_eq!(
        call(
            &f.app,
            "DELETE",
            &format!("/api/admin/groups/{lab}"),
            Value::Null,
            &admin
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (_, mine) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}"),
        Value::Null,
        &jen,
    )
    .await;
    assert_eq!(
        (
            mine["project"]["scope"].clone(),
            mine["project"]["groupId"].clone()
        ),
        (json!("personal"), Value::Null)
    );
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/projects/{project}"),
            Value::Null,
            &kim
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_chat_is_read_only_live_and_forkable(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let mut people = Vec::new();
    for name in ["ana", "ben", "cal"] {
        call(
            &f.app,
            "POST",
            "/api/admin/users",
            json!({"username":name,"password":PASSWORD,"displayName":name,"role":"user"}),
            &admin,
        )
        .await;
        let session = login(&f.app, name).await;
        let (_, me) = call(&f.app, "GET", "/api/session", Value::Null, &session).await;
        people.push((session, me["user"]["id"].as_str().unwrap().to_owned()));
    }
    let [(ana, ana_id), (ben, ben_id), (cy, _)] = <[_; 3]>::try_from(people).ok().unwrap();
    let (_, made) = call(
        &f.app,
        "POST",
        "/api/admin/groups",
        json!({"name":"Pairs"}),
        &admin,
    )
    .await;
    let group = made["group"]["id"].as_str().unwrap().to_owned();
    for user in [&ana_id, &ben_id] {
        call(
            &f.app,
            "PUT",
            &format!("/api/admin/groups/{group}/members/{user}"),
            Value::Null,
            &admin,
        )
        .await;
    }

    // Ana's chat: one turn, with a file attached and an image in the reply.
    let (_, file) = call(
        &f.app,
        "POST",
        "/api/attachments",
        json!({"name":"plan.txt","mimeType":"text/plain","dataBase64":"cGxhbg=="}),
        &ana,
    )
    .await;
    let file = file["id"].as_str().unwrap().to_owned();
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Pairing","model":"fixture-model"}),
        &ana,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            Body::from(json!({"content":"Plan the refactor","model":"fixture-model","attachmentIds":[file],"systemPrompt":"Ana's private instructions","temperature":0.3}).to_string()),
            "application/json",
            &ana,
        ))
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    let conversation: uuid::Uuid = id.parse().unwrap();
    let ana_uuid: uuid::Uuid = ana_id.parse().unwrap();
    let image = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO generated_images (id, owner_id, conversation_id, mime_type, size, data) VALUES ($1,$2,$3,'image/png',4,'\\x89504e47')")
        .bind(image).bind(ana_uuid).bind(conversation).execute(&pool).await.unwrap();
    sqlx::query("UPDATE messages SET content = content || $2 WHERE conversation_id = $1 AND role = 'assistant'")
        .bind(conversation).bind(format!("\n\n![chart](/api/images/{image})")).execute(&pool).await.unwrap();
    let activity = json!([{"kind":"tool","title":"Read the plan"}]);
    // What Chat recalled and learned about Ana while answering is hers alone.
    let own_activity = json!([
        {"kind":"recalled","summary":"Remembered 1 thing","items":[{"id":"m1","text":"Ana is leaving the team in March","pinned":false}]},
        {"kind":"tool","title":"Read the plan"},
        {"kind":"learned","items":[{"id":"m2","text":"Ana prefers small refactors","change":"added"}]},
    ]);
    sqlx::query(
        "UPDATE messages SET activity = $2 WHERE conversation_id = $1 AND role = 'assistant'",
    )
    .bind(conversation)
    .bind(&own_activity)
    .execute(&pool)
    .await
    .unwrap();
    // An image from a reply Ana regenerated away: still the chat's, in no message.
    let dropped = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO generated_images (id, owner_id, conversation_id, mime_type, size, data) VALUES ($1,$2,$3,'image/png',4,'\\x89504e47')")
        .bind(dropped).bind(ana_uuid).bind(conversation).execute(&pool).await.unwrap();
    // Ana's own view keeps her instructions, on the chat and on the reply.
    let (_, own) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &ana,
    )
    .await;
    assert_eq!(
        own["conversation"]["settings"]["systemPrompt"],
        "Ana's private instructions"
    );
    assert_eq!(
        own["conversation"]["messages"][1]["settings"]["systemPrompt"],
        "Ana's private instructions"
    );

    // Not shared: nobody else can open it.
    let shared = format!("/api/shared/{id}");
    assert_eq!(
        call(&f.app, "GET", &shared, Value::Null, &ben).await.0,
        StatusCode::NOT_FOUND
    );
    // Only the owner changes who sees it.
    let share = format!("/api/conversations/{id}/share");
    assert_eq!(
        call(&f.app, "PUT", &share, json!({"scope":"signed_in"}), &ben)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // Shared with the group: Ben reads it, with working links; Cy does not.
    let (status, set) = call(
        &f.app,
        "PUT",
        &share,
        json!({"scope":"group","groupId":group}),
        &ana,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["share"]["groupName"], "Pairs");
    let (status, seen) = call(&f.app, "GET", &shared, Value::Null, &ben).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(
        (seen["mine"].clone(), seen["share"]["ownerName"].clone()),
        (json!(false), json!("ana"))
    );
    assert!(seen["conversation"].get("settings").is_none());
    // Nor do the instructions show on any reply; the model, its sampling and the
    // reply's tool activity do.
    assert!(
        !seen.to_string().contains("Ana's private instructions"),
        "{seen}"
    );
    let reply = &seen["conversation"]["messages"][1];
    assert_eq!(reply["settings"]["model"], "fixture-model");
    assert_eq!(reply["settings"]["temperature"], 0.3);
    assert_eq!(reply["activity"], activity);
    assert!(!seen.to_string().contains("leaving the team"), "{seen}");
    assert!(!seen.to_string().contains("small refactors"), "{seen}");
    // Ana still sees her own.
    let (_, own) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &ana,
    )
    .await;
    assert_eq!(own["conversation"]["messages"][1]["activity"], own_activity);
    let messages = seen["conversation"]["messages"].as_array().unwrap();
    assert_eq!(messages[0]["content"], "Plan the refactor");
    let link = messages[0]["attachments"][0]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(link, format!("/api/shared/{id}/attachments/{file}"));
    assert!(messages[1]["content"]
        .as_str()
        .unwrap()
        .contains(&format!("/api/shared/{id}/images/{image}")));
    let get = |path: String, who: Session| {
        let app = f.app.clone();
        async move {
            app.oneshot(req("GET", &path, Body::empty(), "application/json", &who))
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(get(link.clone(), ben.clone()).await, StatusCode::OK);
    assert_eq!(
        get(format!("/api/shared/{id}/images/{image}"), ben.clone()).await,
        StatusCode::OK
    );
    assert_eq!(
        get(format!("/api/attachments/{file}"), ben.clone()).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&f.app, "GET", &shared, Value::Null, &cy).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(get(link.clone(), cy.clone()).await, StatusCode::NOT_FOUND);
    let (_, page) = call(
        &f.app,
        "GET",
        &format!("/api/groups/{group}"),
        Value::Null,
        &ben,
    )
    .await;
    assert_eq!(page["chats"][0]["title"], "Pairing");
    // Ben still cannot write to it.
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            &format!("/api/conversations/{id}"),
            json!({"title":"Mine"}),
            &ben
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Anyone signed in with the link: Cy too. Ben forks it into his own chat.
    call(&f.app, "PUT", &share, json!({"scope":"signed_in"}), &ana).await;
    assert_eq!(
        call(&f.app, "GET", &shared, Value::Null, &cy).await.0,
        StatusCode::OK
    );
    let (status, forked) = call(&f.app, "POST", &format!("{shared}/fork"), Value::Null, &ben).await;
    assert_eq!(status, StatusCode::CREATED, "{forked}");
    let copy = forked["conversation"]["id"].as_str().unwrap().to_owned();
    let (status, mine) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{copy}"),
        Value::Null,
        &ben,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mine["conversation"]["title"], "Pairing · fork");
    // The fork does not take Ana's instructions, which would steer Ben's chat
    // unseen; it keeps her model and sampling.
    assert!(
        !mine.to_string().contains("Ana's private instructions"),
        "{mine}"
    );
    assert!(mine["conversation"]["settings"]
        .get("systemPrompt")
        .is_none());
    assert_eq!(mine["conversation"]["settings"]["temperature"], 0.3);
    assert_eq!(mine["conversation"]["model"], "fixture-model");
    let copied = mine["conversation"]["messages"].as_array().unwrap();
    assert_eq!(copied.len(), 2);
    assert_eq!(copied[1]["settings"]["temperature"], 0.3);
    assert_eq!(copied[1]["activity"], activity);
    let own_file = copied[0]["attachments"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(own_file, file);
    assert_eq!(
        get(format!("/api/attachments/{own_file}"), ben.clone()).await,
        StatusCode::OK
    );
    let text = copied[1]["content"].as_str().unwrap();
    assert!(!text.contains(&image.to_string()), "{text}");
    assert!(!mine.to_string().contains("leaving the team"), "{mine}");
    // Only the image the shared reply shows came along.
    let images: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM generated_images WHERE conversation_id = $1::uuid",
    )
    .bind(&copy)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(images, 1);
    let own_image = text
        .split("/api/images/")
        .nth(1)
        .unwrap()
        .trim_end_matches(')')
        .to_owned();
    assert_eq!(
        get(format!("/api/images/{own_image}"), ben.clone()).await,
        StatusCode::OK
    );

    // Unsharing ends it for everyone else; the fork stays Ben's.
    call(&f.app, "PUT", &share, json!({"scope":"none"}), &ana).await;
    assert_eq!(
        call(&f.app, "GET", &shared, Value::Null, &cy).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/conversations/{copy}"),
            Value::Null,
            &ben
        )
        .await
        .0,
        StatusCode::OK
    );

    // Deleting the group unshares chats shared with it.
    call(
        &f.app,
        "PUT",
        &share,
        json!({"scope":"group","groupId":group}),
        &ana,
    )
    .await;
    call(
        &f.app,
        "DELETE",
        &format!("/api/admin/groups/{group}"),
        Value::Null,
        &admin,
    )
    .await;
    let (_, after) = call(&f.app, "GET", &share, Value::Null, &ana).await;
    assert_eq!(after["share"]["scope"], "none");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_reply_that_asks_questions_ends_at_the_card(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Pick","model":"auto"}),
        &admin,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let before = f.chats.lock().unwrap().len();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            Body::from(json!({"content":"Help me pick a first task","model":"auto"}).to_string()),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    let calls = f.chats.lock().unwrap()[before..].to_vec();
    assert_eq!(calls.len(), 1, "the reply ends at the questions");
    assert!(calls[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "ask_user"));
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    let reply = detail["conversation"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "assistant")
        .unwrap()
        .clone();
    assert_eq!(reply["status"], "completed", "{reply}");
    assert_eq!(reply["content"], "Let me ask rather than guess.");
    let asked = reply["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "question")
        .unwrap()
        .clone();
    assert_eq!(asked["status"], "asked");
    assert_eq!(asked["questions"][0]["header"], "First task");
    assert_eq!(asked["questions"][0]["options"][0]["recommended"], true);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_project_shows_its_research_to_the_people_who_can_see_it(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"outsider","password":PASSWORD,"displayName":"Out","role":"user"}),
        &admin,
    )
    .await;
    let outsider = login(&f.app, "outsider").await;
    let (_, project) = call(
        &f.app,
        "POST",
        "/api/projects",
        json!({"name":"Gaudi benchmarks"}),
        &admin,
    )
    .await;
    let project = project["project"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/projects/{project}/research");
    let (status, empty) = call(&f.app, "GET", &path, Value::Null, &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty["research"].is_null());

    // A tree with a baseline, a child and two runs, as the tools would leave it.
    let owner: uuid::Uuid = sqlx::query_scalar("SELECT owner_id FROM projects WHERE id=$1::uuid")
        .bind(&project)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (research, base, child) = (
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    sqlx::query("INSERT INTO research(id,project_id,owner_id,goal,metric,direction,run_command) VALUES($1,$2::uuid,$3,'Faster decode','decode_tok_s','max','python bench.py')")
        .bind(research).bind(&project).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch,frozen) VALUES($1,$2,'Baseline','research/baseline',TRUE)")
        .bind(base).bind(research).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,parent_id,title,branch) VALUES($1,$2,$3,'Batch 48','research/batch-48-ab12')")
        .bind(child).bind(research).bind(base).execute(&pool).await.unwrap();
    let run = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,metrics,log_tail,finished_at) VALUES($1,$2,$3,1,'3f2a9c1d0e4b','completed',1512,'{\"decode_tok_s\":1512}','decode_tok_s=1512',NOW())")
        .bind(run).bind(research).bind(base).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,diff,diff_stat) VALUES($1,$2,$3,2,'b7c3a20f1e2d','running','-batch: 16\n+batch: 48','1 file changed')")
        .bind(uuid::Uuid::new_v4()).bind(research).bind(child).execute(&pool).await.unwrap();

    let (_, shown) = call(&f.app, "GET", &path, Value::Null, &admin).await;
    assert_eq!(shown["research"]["metric"], "decode_tok_s");
    assert_eq!(shown["experiments"].as_array().unwrap().len(), 2);
    assert_eq!(shown["experiments"][1]["parentId"], base.to_string());
    assert_eq!(shown["runs"][0]["metric"], 1512.0);
    assert_eq!(shown["runs"][1]["status"], "running");
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/research/runs/{run}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(detail["run"]["log"], "decode_tok_s=1512");
    assert_eq!(detail["run"]["canCancel"], false, "it finished");

    // Someone outside the project sees none of it.
    assert_eq!(
        call(&f.app, "GET", &path, Value::Null, &outsider).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &f.app,
            "GET",
            &format!("/api/research/runs/{run}"),
            Value::Null,
            &outsider
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    // Deleting the project deletes its research.
    call(
        &f.app,
        "DELETE",
        &format!("/api/projects/{project}"),
        Value::Null,
        &admin,
    )
    .await;
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM research_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn changing_the_embedding_model_reindexes_everything(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    call(
        &f.app,
        "POST",
        "/api/admin/users",
        json!({"username":"student","password":PASSWORD,"displayName":"Student","role":"user"}),
        &admin,
    )
    .await;
    let student = login(&f.app, "student").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Thermodynamics"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    upload(
        &f.app,
        &collection,
        "notes.md",
        NOTES.as_bytes().to_vec(),
        &admin,
    )
    .await;
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/saved",
        json!({"kind":"note","title":"Carnot","body":"Efficiency limit of heat engines"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        settled(&f.app, &collection, &admin).await[0]["status"],
        "ready"
    );

    let path = "/api/admin/knowledge/embedding";
    assert_eq!(
        call(&f.app, "GET", path, Value::Null, &student).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &f.app,
            "PATCH",
            path,
            json!({"model":"fixture-embed-2"}),
            &student
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, settings) = call(&f.app, "GET", path, Value::Null, &admin).await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["effective"]["model"], "fixture-embed");
    assert_eq!(settings["chosen"]["model"], Value::Null);
    assert_eq!(
        settings["models"],
        json!(["fixture-embed", "fixture-embed-2"])
    );
    assert_eq!(settings["index"]["documents"], 1);
    for bad in [
        json!({"model":"fixture-model"}),
        json!({"model":""}),
        json!({"color":"blue"}),
        json!({"queryPrefix":"bell\u{7}"}),
        json!({"documentPrefix":"x".repeat(501)}),
    ] {
        assert_eq!(
            call(&f.app, "PATCH", path, bad.clone(), &admin).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    // A new model and passage prefix re-index every document and saved item with them.
    let before = f.embedded.lock().unwrap().len();
    let (status, changed) = call(
        &f.app,
        "PATCH",
        path,
        json!({"model":"fixture-embed-2","documentPrefix":"p: "}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["reindexed"], true);
    assert_eq!(changed["effective"]["model"], "fixture-embed-2");
    assert_eq!(
        changed["effective"]["queryPrefix"], "",
        "the default model's prefix doesn't carry over to a model Chat doesn't know"
    );
    assert_eq!(changed["prefixes"]["fixture-embed"]["queryPrefix"], "q: ");
    assert_eq!(changed["prefixes"]["fixture-embed-2"]["documentPrefix"], "");
    assert_eq!(
        settled(&f.app, &collection, &admin).await[0]["status"],
        "ready"
    );
    let mut saved_done = false;
    for _ in 0..100 {
        let pending: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM saved_items WHERE embedding IS NULL")
                .fetch_one(&pool)
                .await
                .unwrap();
        if pending == 0 {
            saved_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(saved_done, "saved items are embedded again");
    let after: Vec<Value> = f.embedded.lock().unwrap()[before..].to_vec();
    assert!(after.iter().all(|b| b["model"] == "fixture-embed-2"));
    let inputs: Vec<String> = after
        .iter()
        .flat_map(|b| b["input"].as_array().unwrap().clone())
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(
        inputs
            .iter()
            .any(|i| i.starts_with("p: ") && i.contains("Carnot engine")),
        "{inputs:?}"
    );
    assert!(
        inputs.iter().any(|i| i.starts_with("p: Carnot")),
        "{inputs:?}"
    );
    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"Carnot efficiency limit","collectionIds":[collection]}),
        &admin,
    )
    .await;
    assert_eq!(found["results"][0]["name"], "notes.md", "{found}");

    // Saving the same settings again changes nothing; it is all audited.
    let (_, same) = call(
        &f.app,
        "PATCH",
        path,
        json!({"model":"fixture-embed-2"}),
        &admin,
    )
    .await;
    assert_eq!(same["reindexed"], false);
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE action='knowledge.embedding.update'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 2);

    // Back to the defaults re-indexes again.
    let (_, reset) = call(
        &f.app,
        "PATCH",
        path,
        json!({"model":null,"documentPrefix":null}),
        &admin,
    )
    .await;
    assert_eq!(reset["reindexed"], true);
    assert_eq!(reset["effective"]["model"], "fixture-embed");
    assert_eq!(reset["effective"]["documentPrefix"], "d: ");
    assert_eq!(
        settled(&f.app, &collection, &admin).await[0]["status"],
        "ready"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_ampersand_before_wide_characters_is_indexed_and_indexing_goes_on(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Manuals"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    let page = "<html><body><h1>R&D team 用户手册</h1><p>安装 &amp; 配置：Q&A 用户指南。本手册说明如何安装和配置研究计算集群上的软件。</p></body></html>";
    for (name, bytes) in [
        ("manual.html", page.as_bytes().to_vec()),
        ("after.md", b"Files after it are indexed too.".to_vec()),
    ] {
        assert_eq!(
            upload(&f.app, &collection, name, bytes, &admin).await.0,
            StatusCode::CREATED
        );
    }
    let documents = settled(&f.app, &collection, &admin).await;
    for document in &documents {
        assert_eq!(document["status"], "ready", "{document}");
    }
    assert_eq!(documents.len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn passages_keep_the_section_they_sit_under(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Guides"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    let guide = "# Cluster guide\n\nWelcome to the cluster and how to get going on it.\n\n## Install\n\nLoad the compiler module and build the solver from source.\n\n### From a container\n\nPull the image and run the solver inside it.\n\n## Running jobs\n\nSubmit the solver with sbatch and the provided script.\n";
    assert_eq!(
        upload(
            &f.app,
            &collection,
            "guide.md",
            guide.as_bytes().to_vec(),
            &admin
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let documents = settled(&f.app, &collection, &admin).await;
    assert_eq!(documents[0]["status"], "ready", "{}", documents[0]);
    let stored: Vec<(Option<String>, String)> =
        sqlx::query_as("SELECT section, content FROM knowledge_passages ORDER BY ordinal")
            .fetch_all(&pool)
            .await
            .unwrap();
    let sections: Vec<Option<&str>> = stored.iter().map(|(s, _)| s.as_deref()).collect();
    assert_eq!(
        sections,
        [
            None,
            Some("Install"),
            Some("Install › From a container"),
            Some("Running jobs")
        ]
    );
    assert_eq!(
        stored[0].1,
        "Welcome to the cluster and how to get going on it."
    );
    // Only the text is embedded: the section is for keyword search and citations.
    let inputs: Vec<String> = f
        .embedded
        .lock()
        .unwrap()
        .iter()
        .flat_map(|b| b["input"].as_array().cloned().unwrap_or_default())
        .filter_map(|t| t.as_str().map(str::to_owned))
        .collect();
    assert!(
        inputs.contains(&"d: Pull the image and run the solver inside it.".to_owned()),
        "{inputs:?}"
    );
    // A word only the heading has finds the passage, and the hit says where it is.
    let (_, found) = call(
        &f.app,
        "POST",
        "/api/knowledge/search",
        json!({"query":"container","collectionIds":[collection]}),
        &admin,
    )
    .await;
    let top = &found["results"][0];
    assert_eq!(top["section"], "Install › From a container", "{found}");
    assert_eq!(
        top["excerpt"],
        "Pull the image and run the solver inside it."
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn pdf_bookmarks_become_sections(pool: PgPool) {
    // Needs poppler (CI installs it); without it there is nothing to read the PDF with.
    if !pdf_available() {
        return;
    }
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/knowledge/collections",
        json!({"name":"Handbook"}),
        &admin,
    )
    .await;
    let collection = created["collection"]["id"].as_str().unwrap().to_owned();
    let handbook = pdf_with_bookmarks(
        &[
            "Overview. Our cluster has four hundred nodes and a shared parallel file system for everyone. Storage. Scratch space is purged after ninety days so keep results in project space",
            "Graphics cards. Each accelerator node has eight cards and jobs request them with the gres option of sbatch",
        ],
        &[("Overview", 0), ("Storage", 0), ("Graphics cards", 1)],
    );
    assert_eq!(
        upload(&f.app, &collection, "handbook.pdf", handbook, &admin)
            .await
            .0,
        StatusCode::CREATED
    );
    let documents = settled(&f.app, &collection, &admin).await;
    assert_eq!(documents[0]["status"], "ready", "{}", documents[0]);
    let stored: Vec<(Option<i32>, Option<String>, String)> =
        sqlx::query_as("SELECT page, section, content FROM knowledge_passages ORDER BY ordinal")
            .fetch_all(&pool)
            .await
            .unwrap();
    let places: Vec<(Option<i32>, Option<&str>)> =
        stored.iter().map(|(p, s, _)| (*p, s.as_deref())).collect();
    assert_eq!(
        places,
        [
            (Some(1), Some("Overview")),
            (Some(1), Some("Storage")),
            (Some(2), Some("Graphics cards"))
        ],
        "{stored:?}"
    );
    // The bookmark cuts its page where its title appears.
    assert!(stored[0].2.contains("four hundred nodes"), "{stored:?}");
    assert!(!stored[0].2.contains("ninety days"), "{stored:?}");
    assert!(stored[1].2.contains("ninety days"), "{stored:?}");
}

fn attachment(name: &str, bytes: &[u8]) -> Value {
    use base64::Engine;
    json!({"name":name,"mimeType":"application/octet-stream","dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes)})
}

/// Sends a message with files and returns the request the model got.
async fn send_with(
    f: &Fixture,
    session: &Session,
    content: &str,
    files: &[&str],
) -> (String, Value) {
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Documents","model":"fixture-model"}),
        session,
    )
    .await;
    let id = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let before = f.chats.lock().unwrap().len();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            Body::from(
                json!({"content":content,"model":"fixture-model","attachmentIds":files})
                    .to_string(),
            ),
            "application/json",
            session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body().collect().await.unwrap();
    let request = f.chats.lock().unwrap()[before].clone();
    (id, request)
}

fn user_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap()
        .to_owned()
}

#[sqlx::test(migrations = "./migrations")]
async fn any_file_can_be_attached_and_the_model_is_told_what_it_holds(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    // A zip of a small site, sent as its own bytes.
    let site = office::zip(&[
        ("site/index.html", "<img src=\"logo.png\">".into()),
        ("site/logo.png", "x".repeat(3000)),
    ]);
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            "/api/attachments?name=site.zip&type=application%2Fzip",
            Body::from(site),
            "application/octet-stream",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let zip: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        (zip["kind"].as_str(), zip["parts"].as_i64()),
        (Some("file"), Some(2))
    );
    // A CSV too long to read whole is kept as a file, its start shown to the model.
    let csv = format!("station,temp\n{}", "north,21.5\n".repeat(40_000));
    let (status, data) = call(
        &f.app,
        "POST",
        "/api/attachments",
        attachment("readings.csv", csv.as_bytes()),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{data}");
    assert_eq!(data["kind"], "file");
    let ids = [zip["id"].as_str().unwrap(), data["id"].as_str().unwrap()];
    let (_, request) = send_with(&f, &admin, "What is in these?", &ids).await;
    let text = user_text(&request);
    assert!(text.starts_with("What is in these?"), "{text}");
    assert!(text.contains("Attached file \"site.zip\""), "{text}");
    assert!(text.contains("A zip archive with 2 entries. Entries (path and size):\nsite/index.html (1 KB)\nsite/logo.png (3 KB)"), "{text}");
    assert!(text.contains("Attached file \"readings.csv\""), "{text}");
    assert!(
        text.contains("A CSV file. Its first 4 KB:\nstation,temp\nnorth,21.5\n"),
        "{text}"
    );
    assert!(text.contains("[The file continues.]"));
    assert!(
        text.contains("This conversation has no workspace"),
        "{text}"
    );
    assert!(text.len() < 16 * 1024, "{} bytes", text.len());
}

#[sqlx::test(migrations = "./migrations")]
async fn documents_in_a_chat_are_read_whole_with_their_markers(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app, "test-admin").await;
    let word = docx(&[
        "Budget plan for the new lab.".into(),
        "Rent is 1200 a month &amp; power is extra.".into(),
    ]);
    let (status, uploaded) = call(
        &f.app,
        "POST",
        "/api/attachments",
        attachment("plan.docx", &word),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{uploaded}");
    assert_eq!(uploaded["kind"], "document");
    assert_eq!(
        uploaded["mimeType"],
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert!(uploaded.get("searched").is_none(), "{uploaded}");
    let mut files = vec![uploaded["id"].as_str().unwrap().to_owned()];
    let with_pdf = pdf_available();
    if with_pdf {
        let lecture = pdf(&[
            "Lecture seven covers the second law of thermodynamics. Heat flows from hot to cold on its own. This page introduces reservoirs",
            "Refrigerators move heat from a cold reservoir to a hot one by doing work. Their coefficient of performance can exceed one",
        ]);
        let (status, uploaded) = call(
            &f.app,
            "POST",
            "/api/attachments",
            attachment("Lecture 07.pdf", &lecture),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{uploaded}");
        assert_eq!(uploaded["parts"], 2);
        files.push(uploaded["id"].as_str().unwrap().to_owned());
        // A PDF of pictures has nothing to read.
        let (status, refused) = call(
            &f.app,
            "POST",
            "/api/attachments",
            attachment("scan.pdf", &pdf(&["", ""])),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            refused["error"]["message"], "This PDF has no text to read; it may be a scan.",
            "{refused}"
        );
    }
    // A file that isn't what its name says is refused.
    let (status, refused) = call(
        &f.app,
        "POST",
        "/api/attachments",
        attachment("notes.docx", b"plain text, not a Word file"),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("This Word file could not be read"),
        "{refused}"
    );

    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let (id, request) = send_with(&f, &admin, "What do these say?", &refs).await;
    let text = user_text(&request);
    assert!(
        text.starts_with("What do these say?")
            && text.contains("Attached file \"plan.docx\":\nBudget plan for the new lab.\n\nRent is 1200 a month & power is extra.\nEnd of attached file."),
        "{text}"
    );
    if with_pdf {
        assert!(
            text.contains("Attached file \"Lecture 07.pdf\" (2 pages):\n[Page 1]\nLecture seven")
                && text.contains("[Page 2]\nRefrigerators move heat"),
            "{text}"
        );
    }
    // The chat shows the files, and the original downloads as it was uploaded.
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    let shown = &detail["conversation"]["messages"][0]["attachments"];
    assert_eq!(shown[0]["name"], "plan.docx", "{detail}");
    assert_eq!(shown[0]["kind"], "document");
    let response = f
        .app
        .clone()
        .oneshot(req(
            "GET",
            &format!("/api/attachments/{}", files[0]),
            Body::empty(),
            "application/json",
            &admin,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("attachment;"));
    assert_eq!(
        &response.into_body().collect().await.unwrap().to_bytes()[..],
        &word[..]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_long_document_is_searched_by_its_chat_and_goes_with_it(pool: PgPool) {
    let f = fixture(pool.clone()).await;
    let admin = login(&f.app, "test-admin").await;
    // Well past what a model reads whole, with one paragraph worth finding.
    let mut paragraphs: Vec<String> = (0..1000)
        .map(|n| format!("Paragraph {n} describes routine maintenance of the cooling loop, pumps and valves in the plant room."))
        .collect();
    paragraphs.insert(
        600,
        "The Carnot engine efficiency limit is one minus the ratio of the cold to the hot reservoir temperature.".into(),
    );
    let report = docx(&paragraphs);
    let (status, uploaded) = call(
        &f.app,
        "POST",
        "/api/attachments",
        attachment("plant report.docx", &report),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{uploaded}");
    assert_eq!(uploaded["searched"], true);
    let file = uploaded["id"].as_str().unwrap().to_owned();
    // Its collection is the chat's, not one of the person's own.
    let (_, listed) = call(
        &f.app,
        "GET",
        "/api/knowledge/collections",
        Value::Null,
        &admin,
    )
    .await;
    assert!(
        listed["collections"].as_array().unwrap().is_empty(),
        "{listed}"
    );

    // Indexing holds this lock on the collection while it stores passages; the chat
    // takes the collection all the same.
    let mut storing = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM knowledge_collections WHERE attachment_id=$1 FOR KEY SHARE")
        .bind(file.parse::<uuid::Uuid>().unwrap())
        .execute(&mut *storing)
        .await
        .unwrap();
    let (id, request) = send_with(&f, &admin, "What is the Carnot limit?", &[&file]).await;
    storing.commit().await.unwrap();
    let text = user_text(&request);
    assert!(
        text.contains("Attached file \"plant report.docx\" is too long to read whole")
            && !text.contains("Paragraph 3 describes"),
        "{text}"
    );
    let system = request["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("# From the person's documents")
            && system.contains("plant report.docx")
            && system.contains("The Carnot engine efficiency limit is one minus"),
        "{system}"
    );
    assert!(request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "search_knowledge"));
    let collections = |pool: PgPool| {
        let file: uuid::Uuid = file.parse().unwrap();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM knowledge_collections WHERE attachment_id=$1",
            )
            .bind(file)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(collections(pool.clone()).await, 1);
    // The same file in a second chat is indexed again for that chat.
    let (other, _) = send_with(&f, &admin, "Summarise the report", &[&file]).await;
    assert_eq!(collections(pool.clone()).await, 2);
    for chat in [id, other] {
        let (status, _) = call(
            &f.app,
            "DELETE",
            &format!("/api/conversations/{chat}"),
            Value::Null,
            &admin,
        )
        .await;
        assert!(status.is_success());
    }
    assert_eq!(collections(pool.clone()).await, 0);
}
