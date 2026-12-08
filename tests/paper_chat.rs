//! A paper in its project's chats, end to end: a scripted gateway whose model is told
//! about the paper, is offered the paper tools in a chat with no workspace, and
//! changes the paper with them, so the Paper tab's own route shows the new text.
//! Requires a disposable DATABASE_URL.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::{sse::Event, IntoResponse, Sse},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    gateway::Gateway,
    router, AppState,
};
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8085";
const PASSWORD: &str = "fixture-only-password-42";

type Seen = Arc<Mutex<Vec<Value>>>;
/// The tool calls the scripted model makes in its first round of each turn.
type Script = Arc<Mutex<Value>>;

/// Calls the scripted tools, then answers in a line.
async fn chat(
    axum::extract::State((seen, script)): axum::extract::State<(Seen, Script)>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    seen.lock().unwrap().push(body.clone());
    let messages = body["messages"].as_array().unwrap();
    let answered = messages.last().is_some_and(|m| m["role"] == "tool");
    let calls = script.lock().unwrap().clone();
    let stream = async_stream::stream! {
        if !answered && calls.as_array().is_some_and(|c| !c.is_empty()) {
            yield Ok::<_, Infallible>(Event::default().data(json!({"choices":[{"delta":{"tool_calls":calls}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110}}).to_string()));
        } else {
            yield Ok(Event::default().data(json!({"choices":[{"delta":{"content":"Added the section."}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":300,"completion_tokens":20,"total_tokens":320}}).to_string()));
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    Sse::new(stream)
}

struct Fixture {
    app: Router,
    pool: PgPool,
    seen: Seen,
    script: Script,
}

fn calls(list: &[(&str, &str, Value)]) -> Value {
    Value::Array(
        list.iter()
            .enumerate()
            .map(|(i, (id, name, args))| json!({"index":i,"id":id,"function":{"name":name,"arguments":args.to_string()}}))
            .collect(),
    )
}

async fn fixture(pool: PgPool) -> Fixture {
    let seen: Seen = Arc::default();
    let script: Script = Arc::new(Mutex::new(json!([])));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mocks = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data":[{"id":"fixture-model"}]})) }),
        )
        .route(
            "/model/info",
            get(|| async {
                Json(json!({"data":[{"model_name":"fixture-model","model_info":{"mode":"chat","supports_function_calling":true}}]}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(chat).with_state((seen.clone(), script.clone())),
        );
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
    let mut state = AppState::new(auth, pool.clone(), Some(gateway), 4);
    state.followups_enabled = false;
    Fixture {
        app: router(state, "branding".into()),
        pool,
        seen,
        script,
    }
}

struct Session {
    id: Uuid,
    cookie: String,
    csrf: String,
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    session: &Session,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(f: &Fixture) -> Session {
    let request = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"test-admin","password":PASSWORD}).to_string(),
        ))
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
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
    let id = sqlx::query_scalar("SELECT id FROM users WHERE username = 'test-admin'")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    Session {
        id,
        cookie,
        csrf: body["csrfToken"].as_str().unwrap().to_owned(),
    }
}

/// Sends a message in the chat and returns what was streamed back.
async fn say(f: &Fixture, me: &Session, chat: Uuid, text: &str) -> String {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/conversations/{chat}/messages"))
        .header("origin", ORIGIN)
        .header("cookie", &me.cookie)
        .header("x-csrf-token", &me.csrf)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"content": text, "model": "fixture-model"}).to_string(),
        ))
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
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

async fn chat_in(f: &Fixture, me: &Session, project: Option<Uuid>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1, $2, 'Related work', 'fixture-model', $3)")
        .bind(id)
        .bind(me.id)
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
    id
}

fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn another_chat_in_the_project_adds_to_the_paper(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name) VALUES ($1, $2, 'Reef Lab')")
        .bind(project)
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();

    // Before the project has a paper its chats are offered no paper tools.
    let early = chat_in(&f, &me, Some(project)).await;
    say(&f, &me, early, "Hello").await;
    let request = f.seen.lock().unwrap().last().unwrap().clone();
    assert!(!tool_names(&request).iter().any(|n| n.starts_with("paper_")));

    let (status, started) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{project}/papers"),
        json!({"title": "Reef soundscapes", "template": "article"}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{started}");
    let paper = started["paper"]["id"].as_str().unwrap().to_owned();

    // A new chat in the project, with no workspace: the model is told where the
    // paper is and how to change it, and its edit is saved to the project.
    let chat = chat_in(&f, &me, Some(project)).await;
    *f.script.lock().unwrap() = calls(&[(
        "call_1",
        "paper_edit",
        json!({"path": "paper/main.tex", "old_text": "\\section{Introduction}",
            "new_text": "\\section{Introduction}\n\n\\section{Related work}\nReefs are loud.",
            "message": "Add a related work section"}),
    )]);
    f.seen.lock().unwrap().clear();
    let streamed = say(&f, &me, chat, "Add a related work section to the paper").await;
    let requests = f.seen.lock().unwrap().clone();
    let first = &requests[0];
    let system = first["messages"][0]["content"].as_str().unwrap();
    assert!(
        system.contains("- “Reef soundscapes”: a LaTeX paper, paper/main.tex"),
        "{system}"
    );
    assert!(system.contains("change one with paper_edit"), "{system}");
    assert!(!system.contains("write the new text in your reply for the person to paste"));
    let names = tool_names(first);
    for tool in ["paper_read", "paper_edit", "paper_write"] {
        assert!(names.iter().any(|n| n == tool), "{names:?}");
    }
    // The model read the tool's answer before it replied.
    let answered = requests[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(answered["role"], "tool");
    assert!(
        answered["content"]
            .as_str()
            .unwrap()
            .starts_with("Saved paper/main.tex to the project: the Paper tab shows it now."),
        "{answered}"
    );
    assert!(
        streamed.contains("\"summary\":\"Edited paper/main.tex\""),
        "{streamed}"
    );

    // The Paper tab's own route has the new text, saved by the person from this chat.
    let (status, file) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/papers/{paper}/file?path=paper/main.tex"),
        json!(null),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    assert!(file["main"]["content"]
        .as_str()
        .unwrap()
        .contains("\\section{Related work}\nReefs are loud.\n"));
    let (status, history) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/code/log"),
        json!(null),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let text = history.to_string();
    assert!(text.contains("Add a related work section"), "{text}");
    assert!(
        text.contains(&chat.to_string()),
        "the commit leads back to the chat: {text}"
    );

    // The reply keeps the step, with the paper it changed for the link to the tab.
    let activity: Value = sqlx::query_scalar(
        "SELECT activity FROM messages WHERE conversation_id = $1 AND role = 'assistant' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(chat)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let step = activity
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["tool"] == "paper_edit")
        .unwrap_or_else(|| panic!("{activity}"));
    assert_eq!(step["status"], "completed");
    assert_eq!(step["paper"]["id"], json!(paper));
    assert_eq!(step["paper"]["projectId"], json!(project));
    assert_eq!(step["paper"]["path"], "paper/main.tex");

    // A chat outside the project is not offered the tools, and a call to one there
    // changes nothing.
    let outside = chat_in(&f, &me, None).await;
    f.seen.lock().unwrap().clear();
    say(&f, &me, outside, "Rewrite the paper").await;
    let requests = f.seen.lock().unwrap().clone();
    assert!(!tool_names(&requests[0])
        .iter()
        .any(|n| n.starts_with("paper_")));
    let refused = requests[1]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!refused.starts_with("Saved"), "{refused}");
    let (_, after) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/papers/{paper}/file?path=paper/main.tex"),
        json!(null),
        &me,
    )
    .await;
    assert_eq!(after["main"]["sha"], file["main"]["sha"]);
}
