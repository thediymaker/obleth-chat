//! Papers end to end, against real PostgreSQL and git: starting one, writing files on
//! the server inside its folder only, each person's drafts and what others see of
//! them, Save with a three-way merge and each choice for a clash, builds one at a time
//! per person in a stand-in for the workspace pod, who may read which PDF, and
//! comments in the margin. Requires a disposable DATABASE_URL.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig, Identity, Role},
    code::{
        self,
        repo::{self, Repo},
        workspace::{Raw, Shell},
        write::{self, Edit, Written},
    },
    config::PaperBuild,
    files::Files,
    paper::{
        self, build,
        comments::{self, CommentChange, NewComment},
        NewPaper, SaveInput,
    },
    AppState,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8085";

struct Person {
    who: Identity,
    cookie: String,
    csrf: String,
}

async fn person(pool: &PgPool, name: &str) -> Person {
    let id = Uuid::new_v4();
    let username = format!("{}_{}", name.to_lowercase(), &id.simple().to_string()[..8]);
    sqlx::query("INSERT INTO users(id,username,display_name,role)VALUES($1,$2,$3,'user')")
        .bind(id)
        .bind(&username)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes()));
    sqlx::query("INSERT INTO auth_sessions(token_hash,user_id,expires_at)VALUES($1,$2,NOW()+INTERVAL '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(id).execute(pool).await.unwrap();
    let csrf = URL_SAFE_NO_PAD.encode(Sha256::digest(
        format!("obleth-chat-csrf:{token}").as_bytes(),
    ));
    Person {
        who: Identity {
            id,
            username,
            display_name: name.into(),
            role: Role::User,
            session: None,
        },
        cookie: format!("obleth_chat_session={token}"),
        csrf,
    }
}

/// A project of `owner`'s shared with a group of `members`.
async fn project(pool: &PgPool, owner: &Person, members: &[&Person]) -> Uuid {
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO user_groups(id,name) VALUES($1,$2)")
        .bind(group)
        .bind(format!("Lab {}", group.simple()))
        .execute(pool)
        .await
        .unwrap();
    for member in members {
        sqlx::query("INSERT INTO user_group_members(group_id,user_id) VALUES($1,$2)")
            .bind(group)
            .bind(member.who.id)
            .execute(pool)
            .await
            .unwrap();
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,owner_id,name,scope,group_id) VALUES($1,$2,'Throughput study','group',$3)")
        .bind(id)
        .bind(owner.who.id)
        .bind(group)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn app(pool: &PgPool) -> Router {
    let auth = Auth::new(
        pool.clone(),
        AuthConfig {
            origin: ORIGIN.into(),
            session_hours: 12,
            bootstrap_username: None,
            bootstrap_password: None,
            oidc: None,
            login_rate_per_minute: 1000,
            ..AuthConfig::default()
        },
    )
    .await
    .unwrap();
    paper::router(AppState::new(auth, pool.clone(), None, 4))
}

async fn call(
    app: &Router,
    user: &Person,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &user.cookie)
        .header("x-csrf-token", &user.csrf)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let result = app.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let bytes = result.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn raw_call(
    app: &Router,
    user: &Person,
    path: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &user.cookie)
        .body(Body::empty())
        .unwrap();
    let result = app.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let headers = result.headers().clone();
    let bytes = result.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

async fn git(pool: &PgPool, project: Uuid, args: &[&str]) -> String {
    let mut db = pool.acquire().await.unwrap();
    let repo = Repo::load(&mut db, project).await.unwrap();
    repo.git(args).await.unwrap().text()
}

async fn main_of(pool: &PgPool, project: Uuid) -> String {
    let mut db = pool.acquire().await.unwrap();
    repo::head(&mut db, project).await.unwrap().unwrap().0
}

async fn start(pool: &PgPool, who: &Person, project: Uuid, template: &str) -> paper::Paper {
    paper::create(
        pool,
        &who.who,
        project,
        NewPaper {
            title: "Decode throughput".into(),
            template: Some(template.into()),
            folder: None,
            main: None,
            text: None,
            references: None,
        },
    )
    .await
    .unwrap()
}

async fn draft(
    pool: &PgPool,
    paper: &paper::Paper,
    who: &Person,
    path: &str,
    base: &str,
    text: &str,
) {
    paper::keep_draft(pool, paper, who.who.id, path, base, text)
        .await
        .unwrap();
}

async fn save(
    pool: &PgPool,
    who: &Person,
    paper: &paper::Paper,
    choices: &[(&str, &str)],
) -> Value {
    let choices: BTreeMap<String, String> = choices
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    // Choices made on main and the drafts as they are now.
    let (main, revisions) = if choices.is_empty() {
        (None, BTreeMap::new())
    } else {
        (
            Some(main_of(pool, paper.project_id).await),
            revisions(pool, paper, who).await,
        )
    };
    paper::save_drafts(
        pool,
        &who.who,
        paper,
        SaveInput {
            choices,
            main,
            revisions,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn revisions(
    pool: &PgPool,
    paper: &paper::Paper,
    who: &Person,
) -> BTreeMap<String, chrono::DateTime<chrono::Utc>> {
    sqlx::query_as(
        "SELECT path, updated_at FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2",
    )
    .bind(paper.id)
    .bind(who.who.id)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_paper_starts_from_a_skeleton_as_one_commit(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let paper = start(&pool, &ana, p, "acm").await;
    assert_eq!(
        (paper.folder.as_str(), paper.main_file.as_str()),
        ("paper", "main.tex")
    );
    let files = git(&pool, p, &["ls-tree", "-r", "--name-only", "main"]).await;
    assert_eq!(files.trim(), "paper/main.tex\npaper/refs.bib");
    let log = git(
        &pool,
        p,
        &[
            "log",
            "--format=%s|%an|%(trailers:key=Obleth-Paper,valueonly)",
            "main",
        ],
    )
    .await;
    assert_eq!(
        log.trim(),
        format!(
            "Start the paper “Decode throughput” from the ACM conference template|Ana|{}",
            paper.id
        )
    );
    let main = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    assert!(main.starts_with("\\documentclass[sigconf]{acmart}"));

    // A second one goes in the next free folder; one from a file already there
    // keeps that file's folder.
    let second = start(&pool, &ana, p, "ieee").await;
    assert_eq!(second.folder, "paper-2");
    let third = paper::create(
        &pool,
        &ana.who,
        p,
        NewPaper {
            title: "Draft".into(),
            template: None,
            folder: None,
            main: Some("paper-2/main.tex".into()),
            text: None,
            references: None,
        },
    )
    .await;
    assert_eq!(
        third.unwrap_err().0,
        StatusCode::CONFLICT,
        "that file is already a paper"
    );
    let named = paper::create(
        &pool,
        &ana.who,
        p,
        NewPaper {
            title: "Taken".into(),
            template: Some("article".into()),
            folder: Some("paper".into()),
            main: None,
            text: None,
            references: None,
        },
    )
    .await;
    assert_eq!(named.unwrap_err().0, StatusCode::CONFLICT);
    let missing = paper::create(
        &pool,
        &ana.who,
        p,
        NewPaper {
            title: "Gone".into(),
            template: None,
            folder: None,
            main: Some("nowhere/x.tex".into()),
            text: None,
            references: None,
        },
    )
    .await;
    assert_eq!(missing.unwrap_err().0, StatusCode::BAD_REQUEST);
    // Up to ten papers a project.
    for n in 3..=10 {
        paper::create(
            &pool,
            &ana.who,
            p,
            NewPaper {
                title: format!("P{n}"),
                template: Some("article".into()),
                folder: None,
                main: None,
                text: None,
                references: None,
            },
        )
        .await
        .unwrap();
    }
    let over = paper::create(
        &pool,
        &ana.who,
        p,
        NewPaper {
            title: "P11".into(),
            template: Some("article".into()),
            folder: None,
            main: None,
            text: None,
            references: None,
        },
    )
    .await;
    assert_eq!(over.unwrap_err().0, StatusCode::CONFLICT);
}

/// A chat's suggestion starts a paper with the text it wrote: the main file and the
/// references take the skeleton's place in the one commit.
#[sqlx::test(migrations = "./migrations")]
async fn a_paper_starts_with_text_given_for_it(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let app = app(&pool).await;
    let papers = format!("/api/projects/{p}/papers");
    let latex = "\\documentclass{article}\n\\begin{document}\nWaits grow~\\cite{k}.\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n";
    let bib = "@misc{k, title={Queues}, year={2020}}\n";
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "Queue waits", "template": "article", "text": latex, "references": bib}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["paper"]["mainPath"], "paper/main.tex");
    assert_eq!(made["paper"]["template"], "article");
    assert_eq!(git(&pool, p, &["show", "main:paper/main.tex"]).await, latex);
    assert_eq!(git(&pool, p, &["show", "main:paper/refs.bib"]).await, bib);
    assert_eq!(
        git(&pool, p, &["rev-list", "--count", "main"]).await.trim(),
        "1"
    );

    // A deck takes its text too, and keeps the figure its skeleton comes with.
    let deck = "---\nmarp: true\n---\n\n# Queue waits\n";
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "The talk", "kind": "slides", "template": "marp", "text": deck}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(
        git(&pool, p, &["show", "main:slides/slides.md"]).await,
        deck
    );
    let files = git(&pool, p, &["ls-tree", "-r", "--name-only", "main"]).await;
    assert!(files.contains("slides/figures/placeholder.svg"));

    // Empty text is the skeleton; slides have no references; a file already in the
    // project keeps its own text; and text keeps to a text file's size.
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "Plain", "template": "ieee", "text": "  ", "references": ""}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let main = git(&pool, p, &["show", "main:paper-2/main.tex"]).await;
    assert!(main.starts_with("\\documentclass[conference]{IEEEtran}"));
    for body in [
        json!({"title": "X", "kind": "slides", "template": "beamer", "references": bib}),
        json!({"title": "X", "main": "paper/main.tex", "text": latex}),
        json!({"title": "X", "template": "article", "text": "x".repeat(500_001)}),
        json!({"title": "X", "template": "article", "references": "x".repeat(500_001)}),
    ] {
        let (status, _) = call(&app, &ana, "POST", &papers, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (_, list) = call(&app, &ana, "GET", &papers, Value::Null).await;
    assert_eq!(list["papers"].as_array().unwrap().len(), 3);
    assert!(paper::room(&pool, p).await);
}

/// A commit with a link in it, made the way a workspace's sync would send one.
/// A paper offered with long text starts through the route, under the app's own body
/// limit: LaTeX's backslashes double in JSON and other scripts take several bytes a
/// character.
#[sqlx::test(migrations = "./migrations")]
async fn a_paper_starts_with_long_text_through_the_route(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    // As the whole app has it, for every route that sets no limit of its own.
    let app = app(&pool)
        .await
        .layer(axum::extract::DefaultBodyLimit::max(128 * 1024));
    let text = "\\section{Ελληνικά} 日本語の文章です。 \\emph{x}\n".repeat(2600);
    assert!(text.len() > 150_000 && text.len() < write::MAX_TEXT);
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &format!("/api/projects/{p}/papers"),
        json!({"title": "Long", "template": "article", "text": text}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(git(&pool, p, &["show", "main:paper/main.tex"]).await, text);
}

async fn add_link(pool: &PgPool, project: Uuid, user: Uuid) {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let main = {
        let mut db = pool.acquire().await.unwrap();
        repo::head(&mut db, project).await.unwrap().map(|m| m.0)
    };
    run(&["init", "-q", "-b", "main"]);
    let mut db = pool.acquire().await.unwrap();
    let server = Repo::load(&mut db, project).await.unwrap();
    drop(db);
    let bundle = server.bundle(&["main"]).await.unwrap();
    std::fs::write(dir.path().join("in.bundle"), bundle).unwrap();
    run(&["fetch", "-q", "in.bundle", "main:refs/heads/server"]);
    run(&["checkout", "-q", "-B", "main", "server"]);
    std::os::unix::fs::symlink("/etc", dir.path().join("paper/etc")).unwrap();
    run(&["add", "paper/etc"]);
    run(&["commit", "-q", "-m", "A link"]);
    let old = format!("^{}", main.clone().unwrap());
    run(&["bundle", "create", "-q", "out.bundle", "HEAD", &old]);
    let bundle = std::fs::read(dir.path().join("out.bundle")).unwrap();
    let moved = repo::advance(pool, project, user, main.as_deref(), &bundle)
        .await
        .unwrap();
    assert!(matches!(moved, repo::Advance::Moved { .. }));
}

#[sqlx::test(migrations = "./migrations")]
async fn writing_on_the_server_keeps_to_the_folder_and_its_limits(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let who = code::author(&ana.who);
    for bad in [
        "../x.tex",
        "/etc/passwd",
        "paper/../../x.tex",
        ".git/config",
        "paper/.git/hooks/post",
        "other/x.tex",
        "paper",
    ] {
        assert!(write::within(&paper.folder, bad).is_err(), "{bad}");
        let put = paper::keep_draft(
            &pool,
            &paper,
            ana.who.id,
            bad,
            &main_of(&pool, p).await,
            "x",
        )
        .await;
        assert!(put.is_err(), "{bad}");
    }
    assert_eq!(
        write::within(&paper.folder, "paper/./sections//intro.tex").unwrap(),
        "paper/sections/intro.tex"
    );

    // Text up to 500,000 bytes, figures up to 10 MB.
    let main = main_of(&pool, p).await;
    let big = "x".repeat(write::MAX_TEXT + 1);
    let err = paper::keep_draft(&pool, &paper, ana.who.id, "paper/big.tex", &main, &big)
        .await
        .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(write::MAX_FIGURE + 1, 0);
    let err = paper::add_figure(&pool, &ana.who, &paper, "paper/figures/big.png", png)
        .await
        .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    let err = paper::add_figure(
        &pool,
        &ana.who,
        &paper,
        "paper/figures/plot.png",
        b"<svg/>".to_vec(),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST, "not a PNG");
    // LaTeX places PNG, JPEG and PDF: an EPS, SVG, GIF or WebP is refused with what
    // to do.
    for (name, bytes, says) in [
        ("plot.eps", &b"%!PS-Adobe-3.0 EPSF-3.0"[..], "An EPS figure"),
        (
            "plot.svg",
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
            "LaTeX cannot place an SVG",
        ),
        (
            "plot.gif",
            &b"GIF89a"[..],
            "LaTeX cannot place a GIF figure",
        ),
        (
            "plot.webp",
            &b"RIFF\0\0\0\0WEBPVP8 "[..],
            "LaTeX cannot place a WebP figure",
        ),
        (
            "plot.bmp",
            &b"BM"[..],
            "A figure is a PNG, JPEG or PDF file",
        ),
    ] {
        let err = paper::add_figure(
            &pool,
            &ana.who,
            &paper,
            &format!("paper/figures/{name}"),
            bytes.to_vec(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST, "{name}");
        assert!(err.1.starts_with(says), "{name}: {}", err.1);
    }
    let added = paper::add_figure(
        &pool,
        &ana.who,
        &paper,
        "paper/figures/plot.png",
        b"\x89PNG\r\n\x1a\nrest".to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(added["path"], "paper/figures/plot.png");
    assert_eq!(
        git(&pool, p, &["log", "-1", "--format=%s|%an", "main"])
            .await
            .trim(),
        "Add the figure paper/figures/plot.png|Ana"
    );

    // Nothing is written over or through a link, or where a folder is, and a build
    // leaves links out.
    add_link(&pool, p, ana.who.id).await;
    let main = main_of(&pool, p).await;
    let pod = FakePod {
        seen: Arc::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(1)),
        exit: "0",
    };
    build::execute(&pool, &paper, ana.who.id, PaperBuild::Tectonic, &pod).await;
    let sent = pod.seen.lock().unwrap()[0].clone();
    assert_eq!(names(&sent), ["figures/plot.png", "main.tex", "refs.bib"]);
    for path in ["paper/etc", "paper/etc/passwd"] {
        let out = write::commit(
            &pool,
            p,
            ana.who.id,
            Some(&main),
            &[Edit {
                path: path.into(),
                content: Some(b"x".to_vec()),
            }],
            &who,
            "Try",
        )
        .await;
        assert_eq!(out.unwrap_err().0, StatusCode::BAD_REQUEST, "{path}");
    }
    let out = write::commit(
        &pool,
        p,
        ana.who.id,
        Some(&main),
        &[Edit {
            path: "paper/figures".into(),
            content: Some(b"x".to_vec()),
        }],
        &who,
        "Try",
    )
    .await;
    assert_eq!(out.unwrap_err().0, StatusCode::CONFLICT);
    let out = write::commit(
        &pool,
        p,
        ana.who.id,
        Some(&main),
        &[Edit {
            path: "paper/main.tex/x".into(),
            content: Some(b"x".to_vec()),
        }],
        &who,
        "Try",
    )
    .await;
    assert_eq!(out.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(main_of(&pool, p).await, main, "nothing was written");

    // A commit moves main from the expected main, and fails cleanly from another.
    let edits = [Edit {
        path: "paper/notes.tex".into(),
        content: Some(b"Notes\n".to_vec()),
    }];
    let Written::Moved { main: moved, .. } =
        write::commit(&pool, p, ana.who.id, Some(&main), &edits, &who, "Notes")
            .await
            .unwrap()
    else {
        panic!("main should move");
    };
    let stale = write::commit(&pool, p, ana.who.id, Some(&main), &edits, &who, "Again")
        .await
        .unwrap();
    assert!(matches!(stale, Written::Stale));
    assert_eq!(main_of(&pool, p).await, moved);
    let same = write::commit(&pool, p, ana.who.id, Some(&moved), &edits, &who, "Same")
        .await
        .unwrap();
    assert!(matches!(same, Written::Unchanged { .. }));
    // Removing a file.
    let gone = [Edit {
        path: "paper/notes.tex".into(),
        content: None,
    }];
    assert!(matches!(
        write::commit(&pool, p, ana.who.id, Some(&moved), &gone, &who, "Drop")
            .await
            .unwrap(),
        Written::Moved { .. }
    ));
    assert!(!git(&pool, p, &["ls-tree", "-r", "--name-only", "main"])
        .await
        .contains("notes.tex"));
}

#[sqlx::test(migrations = "./migrations")]
async fn drafts_are_each_persons_and_save_merges_what_others_saved(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let original = git(&pool, p, &["show", "main:paper/main.tex"]).await;

    // Each keeps their own text; the other sees only that they have unsaved changes.
    let ana_text = original.replace(
        "\\section{Introduction}",
        "\\section{Introduction and aims}",
    );
    let ben_text = original.replace("\\section{Conclusion}", "\\section{Conclusions}");
    draft(&pool, &paper, &ana, "paper/main.tex", &base, &ana_text).await;
    draft(&pool, &paper, &ben, "paper/main.tex", &base, &ben_text).await;
    let app = app(&pool).await;
    let (status, state) = call(
        &app,
        &ben,
        "GET",
        &format!("/api/projects/{p}/papers/{}/state", paper.id),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["drafts"][0]["path"], "paper/main.tex");
    assert_eq!(state["others"][0]["person"]["name"], "Ana");
    assert_eq!(state["others"][0]["path"], "paper/main.tex");
    let (_, file) = call(
        &app,
        &ben,
        "GET",
        &format!(
            "/api/projects/{p}/papers/{}/file?path=paper/main.tex",
            paper.id
        ),
        json!(null),
    )
    .await;
    assert_eq!(file["draft"]["content"], ben_text.as_str());
    assert_eq!(file["main"]["content"], original.as_str());

    // Ana saves first; her draft goes and main moves.
    let out = save(&pool, &ana, &paper, &[]).await;
    assert_eq!(out["state"], "saved");
    assert_eq!(out["message"], "Update paper/main.tex");
    assert_eq!(
        git(&pool, p, &["log", "-1", "--format=%an", "main"])
            .await
            .trim(),
        "Ana"
    );
    let (_, file) = call(
        &app,
        &ben,
        "GET",
        &format!(
            "/api/projects/{p}/papers/{}/file?path=paper/main.tex",
            paper.id
        ),
        json!(null),
    )
    .await;
    assert_eq!(
        file["base"]["content"],
        original.as_str(),
        "the text Ben began from comes with his draft"
    );

    // Ben changed other lines: his save combines both.
    let out = save(&pool, &ben, &paper, &[]).await;
    assert_eq!(out["state"], "saved", "{out}");
    let now = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    assert!(now.contains("Introduction and aims") && now.contains("\\section{Conclusions}"));
    let (_, state) = call(
        &app,
        &ben,
        "GET",
        &format!("/api/projects/{p}/papers/{}/state", paper.id),
        json!(null),
    )
    .await;
    assert_eq!(state["drafts"], json!([]));
    assert_eq!(state["others"], json!([]));
}

/// A draft write names the stored draft it was typed over; one typed over an older
/// draft, from a second tab or an answer that arrived late, is refused and the newer
/// text stays.
#[sqlx::test(migrations = "./migrations")]
async fn a_draft_typed_over_an_older_draft_is_refused(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let app = app(&pool).await;
    let path = format!("/api/projects/{p}/papers/{}/draft", paper.id);
    let put = |content: &str, revision: Value| json!({"path": "paper/main.tex", "base": base, "content": content, "revision": revision});
    let stored = || async {
        sqlx::query_scalar::<_, String>("SELECT content FROM paper_drafts WHERE owner_id = $1")
            .bind(ana.who.id)
            .fetch_optional(&pool)
            .await
            .unwrap()
    };

    let (status, first) = call(&app, &ana, "PUT", &path, put("one\n", json!(null))).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let one = first["draft"]["updatedAt"].clone();
    // A second tab that began before the draft existed.
    let (status, body) = call(&app, &ana, "PUT", &path, put("other tab\n", json!(null))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "draft_changed");
    assert_eq!(stored().await.as_deref(), Some("one\n"));

    let (status, second) = call(&app, &ana, "PUT", &path, put("one two\n", one.clone())).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let two = second["draft"]["updatedAt"].clone();
    assert_ne!(one, two, "each write moves the revision on");
    // The first text again, as an answer that arrived late would write it.
    let (status, _) = call(&app, &ana, "PUT", &path, put("one\n", one.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stored().await.as_deref(), Some("one two\n"));

    // Dropping the draft is held to the same rule.
    let discard = |revision: &Value| {
        format!(
            "{path}?path=paper/main.tex&revision={}",
            revision.as_str().unwrap().replace('+', "%2B")
        )
    };
    let (status, _) = call(&app, &ana, "DELETE", &discard(&one), json!(null)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stored().await.as_deref(), Some("one two\n"));
    let (status, _) = call(&app, &ana, "DELETE", &discard(&two), json!(null)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(stored().await, None);
    // With no draft stored, text typed over the one that went is kept again.
    let (status, _) = call(&app, &ana, "PUT", &path, put("again\n", two)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored().await.as_deref(), Some("again\n"));
}

#[sqlx::test(migrations = "./migrations")]
async fn several_files_are_read_at_once_each_with_the_persons_draft(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let original = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    draft(&pool, &paper, &ana, "paper/main.tex", &base, "Ana's text").await;
    let app = app(&pool).await;
    let path = format!("/api/projects/{p}/papers/{}/files", paper.id);
    let (status, read) = call(
        &app,
        &ben,
        "POST",
        &path,
        json!({"paths": ["paper/main.tex", "paper/missing.tex", "paper/main.tex"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let files = read["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["path"], "paper/main.tex");
    assert_eq!(files[0]["main"]["content"], original.as_str());
    assert_eq!(files[0]["main"]["sha"], base.as_str());
    // Another person's draft is theirs alone.
    assert_eq!(files[0]["draft"], Value::Null);
    assert_eq!(files[1]["main"]["exists"], false);
    let (_, mine) = call(
        &app,
        &ana,
        "POST",
        &path,
        json!({"paths": ["paper/main.tex"]}),
    )
    .await;
    assert_eq!(mine["files"][0]["draft"]["content"], "Ana's text");
    // Only the paper's own folder, and a bounded number at once.
    let (status, _) = call(
        &app,
        &ana,
        "POST",
        &path,
        json!({"paths": ["../secret.tex"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let many: Vec<String> = (0..31).map(|i| format!("paper/f{i}.tex")).collect();
    let (status, _) = call(&app, &ana, "POST", &path, json!({ "paths": many })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let outsider = person(&pool, "Cy").await;
    let (status, _) = call(
        &app,
        &outsider,
        "POST",
        &path,
        json!({"paths": ["paper/main.tex"]}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_clash_is_not_saved_until_the_person_chooses(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let original = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    let title =
        |t: &str| original.replace("\\title{Title of the paper}", &format!("\\title{{{t}}}"));
    let bib = git(&pool, p, &["show", "main:paper/refs.bib"]).await;

    draft(
        &pool,
        &paper,
        &ana,
        "paper/main.tex",
        &base,
        &title("Ana's title"),
    )
    .await;
    save(&pool, &ana, &paper, &[]).await;
    // Ben changed the same line, and a second file nobody else touched.
    draft(
        &pool,
        &paper,
        &ben,
        "paper/main.tex",
        &base,
        &title("Ben's title"),
    )
    .await;
    draft(
        &pool,
        &paper,
        &ben,
        "paper/refs.bib",
        &base,
        &format!("{bib}% more\n"),
    )
    .await;
    let before = main_of(&pool, p).await;
    let out = save(&pool, &ben, &paper, &[]).await;
    assert_eq!(out["state"], "conflict");
    assert_eq!(
        main_of(&pool, p).await,
        before,
        "nothing is saved while a file clashes"
    );
    let clash = &out["conflicts"][0];
    assert_eq!(clash["path"], "paper/main.tex");
    assert_eq!(clash["by"], json!(["Ana"]));
    assert!(clash["theirs"].as_str().unwrap().contains("Ana's title"));
    let merged = clash["merged"].as_str().unwrap();
    assert!(merged.contains("<<<<<<< your version") && merged.contains(">>>>>>> saved version"));

    // Edit the combined text: saving it with the markers still in is refused.
    let main = out["main"].as_str().unwrap().to_owned();
    draft(&pool, &paper, &ben, "paper/main.tex", &main, merged).await;
    let refused = paper::save_drafts(&pool, &ben.who, &paper, SaveInput::default()).await;
    assert_eq!(refused.unwrap_err().0, StatusCode::BAD_REQUEST);
    draft(
        &pool,
        &paper,
        &ben,
        "paper/main.tex",
        &main,
        &title("Ana's and Ben's title"),
    )
    .await;
    let out = save(&pool, &ben, &paper, &[]).await;
    assert_eq!(out["state"], "saved");
    assert_eq!(out["saved"], json!(["paper/main.tex", "paper/refs.bib"]));
    assert!(git(&pool, p, &["show", "main:paper/main.tex"])
        .await
        .contains("Ana's and Ben's title"));

    // Keep mine: the person's text goes over the other.
    let base = main_of(&pool, p).await;
    draft(
        &pool,
        &paper,
        &ana,
        "paper/main.tex",
        &base,
        &title("Ana again"),
    )
    .await;
    draft(
        &pool,
        &paper,
        &ben,
        "paper/main.tex",
        &base,
        &title("Ben again"),
    )
    .await;
    save(&pool, &ana, &paper, &[]).await;
    assert_eq!(save(&pool, &ben, &paper, &[]).await["state"], "conflict");
    let out = save(&pool, &ben, &paper, &[("paper/main.tex", "mine")]).await;
    assert_eq!(out["state"], "saved");
    assert!(git(&pool, p, &["show", "main:paper/main.tex"])
        .await
        .contains("Ben again"));

    // Take theirs: the draft goes and nothing is committed.
    let base = main_of(&pool, p).await;
    draft(
        &pool,
        &paper,
        &ana,
        "paper/main.tex",
        &base,
        &title("Ana last"),
    )
    .await;
    draft(
        &pool,
        &paper,
        &ben,
        "paper/main.tex",
        &base,
        &title("Ben last"),
    )
    .await;
    save(&pool, &ana, &paper, &[]).await;
    let before = main_of(&pool, p).await;
    let out = save(&pool, &ben, &paper, &[("paper/main.tex", "theirs")]).await;
    assert_eq!(out["state"], "unchanged");
    assert_eq!(main_of(&pool, p).await, before);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM paper_drafts WHERE owner_id = $1")
        .bind(ben.who.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// Text typed while Save runs stays a draft from the main it began on, so the next
/// Save combines it with what others saved instead of writing over their change.
#[sqlx::test(migrations = "./migrations")]
async fn text_typed_during_a_save_keeps_what_others_saved(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let original = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    let mine = original.replace(
        "\\section{Introduction}",
        "\\section{Introduction and aims}",
    );
    let theirs = original.replace("\\section{Conclusion}", "\\section{Conclusions}");
    assert!(mine != original && theirs != original);
    draft(&pool, &paper, &ben, "paper/main.tex", &base, &theirs).await;
    save(&pool, &ben, &paper, &[]).await;
    draft(&pool, &paper, &ana, "paper/main.tex", &base, &mine).await;

    // Ana types while her save commits: main moving is the moment.
    let typed = format!("{mine}% typed while saving\n");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION typing() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           UPDATE paper_drafts SET content = content || '% typed while saving' || chr(10),
               updated_at = clock_timestamp() WHERE owner_id = '{}';
           RETURN NEW; END $$",
        ana.who.id
    )))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER typing AFTER UPDATE ON project_code FOR EACH ROW EXECUTE FUNCTION typing()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let out = save(&pool, &ana, &paper, &[]).await;
    assert_eq!(out["state"], "saved", "{out}");
    sqlx::query("DROP TRIGGER typing ON project_code")
        .execute(&pool)
        .await
        .unwrap();
    let left: (String, String) =
        sqlx::query_as("SELECT base, content FROM paper_drafts WHERE owner_id = $1")
            .bind(ana.who.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        left,
        (base.clone(), typed),
        "the draft keeps the main it began on"
    );

    let out = save(&pool, &ana, &paper, &[]).await;
    assert_eq!(out["state"], "saved", "{out}");
    let now = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    assert!(now.contains("\\section{Conclusions}"), "Ben's change stays");
    assert!(now.contains("Introduction and aims") && now.contains("% typed while saving"));
}

/// "Keep mine" and "Take theirs" hold only for what the person was shown: when main
/// moved again, or their draft changed, since the clash was shown, it is shown again.
#[sqlx::test(migrations = "./migrations")]
async fn a_choice_on_a_clash_holds_only_for_what_was_shown(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let cat = person(&pool, "Cat").await;
    let p = project(&pool, &ana, &[&ben, &cat]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let original = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    let title =
        |t: &str| original.replace("\\title{Title of the paper}", &format!("\\title{{{t}}}"));
    draft(&pool, &paper, &ana, "paper/main.tex", &base, &title("Ana")).await;
    draft(&pool, &paper, &ben, "paper/main.tex", &base, &title("Ben")).await;
    save(&pool, &ana, &paper, &[]).await;
    let shown = save(&pool, &ben, &paper, &[]).await;
    assert_eq!(shown["state"], "conflict");
    let shown_main = shown["main"].as_str().unwrap().to_owned();
    let shown_rev: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(shown["conflicts"][0]["revision"].clone()).unwrap();
    let choose = |choice: &str, main: &str, rev| SaveInput {
        choices: BTreeMap::from([("paper/main.tex".to_string(), choice.to_string())]),
        main: Some(main.to_string()),
        revisions: BTreeMap::from([("paper/main.tex".to_string(), rev)]),
        ..Default::default()
    };

    // Cat saves the same file while Ben's dialog is open.
    let now = main_of(&pool, p).await;
    draft(&pool, &paper, &cat, "paper/main.tex", &now, &title("Cat")).await;
    save(&pool, &cat, &paper, &[]).await;
    let after_cat = main_of(&pool, p).await;
    for choice in ["mine", "theirs"] {
        let out = paper::save_drafts(
            &pool,
            &ben.who,
            &paper,
            choose(choice, &shown_main, shown_rev),
        )
        .await
        .unwrap();
        assert_eq!(out["state"], "conflict", "{choice}: {out}");
        assert_eq!(out["main"], after_cat.as_str());
        assert!(out["conflicts"][0]["theirs"]
            .as_str()
            .unwrap()
            .contains("{Cat}"));
        assert_eq!(main_of(&pool, p).await, after_cat, "Cat's save stands");
        assert_eq!(
            revisions(&pool, &paper, &ben).await.len(),
            1,
            "Ben's draft stays"
        );
    }

    // Ben types again: a choice on the main now, but on his older text, is asked again.
    draft(
        &pool,
        &paper,
        &ben,
        "paper/main.tex",
        &base,
        &title("Ben, later"),
    )
    .await;
    let out = paper::save_drafts(
        &pool,
        &ben.who,
        &paper,
        choose("mine", &after_cat, shown_rev),
    )
    .await
    .unwrap();
    assert_eq!(out["state"], "conflict", "{out}");
    assert_eq!(main_of(&pool, p).await, after_cat);

    // On what is shown now, the choice is made.
    let rev = revisions(&pool, &paper, &ben).await["paper/main.tex"];
    let out = paper::save_drafts(&pool, &ben.who, &paper, choose("mine", &after_cat, rev))
        .await
        .unwrap();
    assert_eq!(out["state"], "saved", "{out}");
    assert!(git(&pool, p, &["show", "main:paper/main.tex"])
        .await
        .contains("{Ben, later}"));
}

/// A stand-in for the person's pod: it records each build and answers as the
/// build script does, after `gate` lets it go.
#[derive(Clone)]
struct FakePod {
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    gate: Arc<tokio::sync::Semaphore>,
    exit: &'static str,
}

/// What a chat in the project does to a paper with its tools, as the turn loop calls
/// them: no workspace is involved, and the Paper tab's own routes show the result.
#[sqlx::test(migrations = "./migrations")]
async fn a_chat_in_the_project_reads_and_changes_a_paper(pool: PgPool) {
    use paper::tools;
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let eve = person(&pool, "Eve").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let chat = Uuid::new_v4();
    let started = main_of(&pool, p).await;
    let run = |who: &Person, name: &'static str, args: Value| {
        let (pool, who) = (pool.clone(), who.who.clone());
        async move { tools::call(&pool, &who, p, chat, false, name, &args.to_string()).await }
    };

    // Another member's chat sees the paper Ana started, and reads it as saved.
    let listed = run(&ben, tools::READ, json!({})).await;
    assert!(listed.ok, "{}", listed.output);
    assert!(listed
        .output
        .contains("“Decode throughput”, a LaTeX paper, main file paper/main.tex"));
    assert!(listed.output.contains("- paper/main.tex (text, "));
    assert!(listed.output.contains("- paper/refs.bib (text, "));
    let read = run(&ben, tools::READ, json!({"path": "paper/main.tex"})).await;
    assert!(read.ok, "{}", read.output);
    assert!(read.output.starts_with("1: "), "{}", read.output);
    assert!(read.output.contains("\\section{Introduction}"));
    assert_eq!(read.summary, "Read paper/main.tex");
    assert!(read.paper.is_none());
    // A path without the folder is the only paper's.
    let short = run(&ben, tools::READ, json!({"path": "refs.bib", "limit": 3})).await;
    assert!(
        short.ok && short.output.contains("Use offset=4 to read on"),
        "{}",
        short.output
    );
    assert_eq!(main_of(&pool, p).await, started, "reading saves nothing");

    // A change is one commit by the person whose chat it is, on the files the Paper
    // tab shows, and the history leads back to the paper and the chat.
    let edited = run(
        &ben,
        tools::EDIT,
        json!({"path": "paper/main.tex", "old_text": "\\section{Introduction}",
            "new_text": "\\section{Introduction}\nReefs are loud.", "message": "Say that reefs are loud"}),
    )
    .await;
    assert!(edited.ok, "{}", edited.output);
    assert!(edited
        .output
        .contains("Saved paper/main.tex to the project: the Paper tab shows it now."));
    assert!(edited.output.contains("presses Build"));
    assert!(!edited.output.contains("workspace"));
    assert_eq!(edited.summary, "Edited paper/main.tex");
    assert_eq!(edited.detail, "-1 +2 lines");
    let link = edited.paper.unwrap();
    assert_eq!(link["id"], json!(paper.id));
    assert_eq!(link["projectId"], json!(p));
    assert_eq!(link["path"], "paper/main.tex");
    let after_edit = main_of(&pool, p).await;
    assert_ne!(after_edit, started);
    let log = git(
        &pool,
        p,
        &["log", "-1", "--format=%an|%s|%(trailers:key=Obleth-Paper,valueonly,separator=)|%(trailers:key=Obleth-Chat,valueonly,separator=)"],
    )
    .await;
    assert_eq!(
        log.trim(),
        format!("Ben|Say that reefs are loud|{}|{chat}", paper.id)
    );
    assert_eq!(
        git(
            &pool,
            p,
            &["rev-list", "--count", &format!("{started}..main")]
        )
        .await
        .trim(),
        "1"
    );
    let app = app(&pool).await;
    let (_, file) = call(
        &app,
        &ana,
        "GET",
        &format!(
            "/api/projects/{p}/papers/{}/file?path=paper/main.tex",
            paper.id
        ),
        json!(null),
    )
    .await;
    assert_eq!(file["main"]["sha"], json!(after_edit));
    assert!(file["main"]["content"]
        .as_str()
        .unwrap()
        .contains("\\section{Introduction}\nReefs are loud.\n"));

    // A new file goes in the paper's folder, and its text ends with a newline.
    let written = run(
        &ben,
        tools::WRITE,
        json!({"path": "sections/related.tex", "content": "\\section{Related work}"}),
    )
    .await;
    assert!(written.ok, "{}", written.output);
    assert_eq!(written.summary, "Wrote paper/sections/related.tex");
    assert_eq!(
        git(&pool, p, &["show", "main:paper/sections/related.tex"]).await,
        "\\section{Related work}\n"
    );
    assert_eq!(
        git(&pool, p, &["log", "-1", "--format=%s"]).await.trim(),
        "Add paper/sections/related.tex"
    );
    // The same text again changes nothing and makes no commit.
    let at = main_of(&pool, p).await;
    let again = run(
        &ben,
        tools::WRITE,
        json!({"path": "paper/sections/related.tex", "content": "\\section{Related work}\n"}),
    )
    .await;
    assert!(
        again.ok && again.output.contains("nothing changed") && again.paper.is_none(),
        "{}",
        again.output
    );
    assert_eq!(main_of(&pool, p).await, at);

    // What it refuses, each with what to do instead, and nothing is saved.
    for (name, args, why) in [
        (
            tools::WRITE,
            json!({"path": "paper/figs/plot.png", "content": "x"}),
            "is a figure",
        ),
        (
            tools::WRITE,
            json!({"path": "paper/run.sh", "content": "x"}),
            "not a kind of text file",
        ),
        (
            tools::WRITE,
            json!({"path": "paper/../../x.tex", "content": "x"}),
            "inside the paper's folder",
        ),
        (
            tools::WRITE,
            json!({"path": "paper/.git/x.tex", "content": "x"}),
            "inside the paper's folder",
        ),
        (
            tools::WRITE,
            json!({"path": "paper/big.tex", "content": "x".repeat(write::MAX_TEXT + 1)}),
            "500,000 bytes",
        ),
        (
            tools::WRITE,
            json!({"content": "x"}),
            "Give the file's path",
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "old_text": "", "new_text": "x"}),
            "use paper_write",
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "old_text": "\\section{Nowhere}", "new_text": "x"}),
            "with paper_read",
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "old_text": "\\section", "new_text": "\\sect"}),
            "appears",
        ),
        (
            tools::EDIT,
            json!({"path": "paper/none.tex", "old_text": "a", "new_text": "b"}),
            "Create it with paper_write",
        ),
        (
            tools::READ,
            json!({"path": "paper/none.tex"}),
            "There is no paper/none.tex",
        ),
    ] {
        let refused = run(&ben, name, args.clone()).await;
        assert!(!refused.ok, "{name} {args}");
        assert!(
            refused.output.starts_with("Error: ") && refused.output.contains(why),
            "{name}: {}",
            refused.output
        );
        assert!(refused.paper.is_none());
    }
    let bad = tools::call(&pool, &ben.who, p, chat, false, tools::EDIT, "not json").await;
    assert!(!bad.ok);
    assert_eq!(main_of(&pool, p).await, at);

    // Someone outside the project gets nothing, whatever project their chat names.
    let outside = run(&eve, tools::READ, json!({"path": "paper/main.tex"})).await;
    assert!(
        !outside.ok && outside.output.contains("no paper"),
        "{}",
        outside.output
    );
    let outside = run(
        &eve,
        tools::WRITE,
        json!({"path": "paper/main.tex", "content": "gone"}),
    )
    .await;
    assert!(!outside.ok);
    assert_eq!(main_of(&pool, p).await, at);

    // Ana has unsaved typing on the Paper tab; her chat's change is saved beside it,
    // says so, and her Save combines the two.
    let text = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    draft(
        &pool,
        &paper,
        &ana,
        "paper/main.tex",
        &at,
        &text.replace("\\section{Conclusion}", "\\section{Conclusions}"),
    )
    .await;
    let with_draft = tools::call(
        &pool,
        &ana.who,
        p,
        chat,
        true,
        tools::EDIT,
        &json!({"path": "paper/main.tex", "old_text": "Reefs are loud.", "new_text": "Reefs are very loud."}).to_string(),
    )
    .await;
    assert!(with_draft.ok, "{}", with_draft.output);
    assert!(with_draft.output.contains("unsaved changes of their own"));
    assert!(with_draft
        .output
        .contains("This workspace's copy of the file changes at its next sync."));
    assert_eq!(
        git(&pool, p, &["log", "-1", "--format=%an|%s"])
            .await
            .trim(),
        "Ana|Update paper/main.tex"
    );
    let saved = save(&pool, &ana, &paper, &[]).await;
    assert_eq!(saved["state"], "saved", "{saved}");
    let text = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    assert!(text.contains("Reefs are very loud.") && text.contains("\\section{Conclusions}"));
}

/// A tool call that lost its text, or sent it as something else, is refused and
/// changes nothing; an empty string sent on purpose still removes the words.
#[sqlx::test(migrations = "./migrations")]
async fn a_paper_tool_call_without_its_text_changes_nothing(pool: PgPool) {
    use paper::tools;
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    start(&pool, &ana, p, "article").await;
    let chat = Uuid::new_v4();
    let run = |name: &'static str, args: Value| {
        let (pool, who) = (pool.clone(), ana.who.clone());
        async move { tools::call(&pool, &who, p, chat, false, name, &args.to_string()).await }
    };
    let before = main_of(&pool, p).await;
    for (name, args) in [
        (tools::WRITE, json!({"path": "paper/main.tex"})),
        (
            tools::WRITE,
            json!({"path": "paper/main.tex", "content": null}),
        ),
        (
            tools::WRITE,
            json!({"path": "paper/main.tex", "content": 7}),
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "old_text": "\\section{Introduction}"}),
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "old_text": "\\section{Introduction}", "new_text": null}),
        ),
        (
            tools::EDIT,
            json!({"path": "paper/main.tex", "new_text": "x"}),
        ),
    ] {
        let called = run(name, args.clone()).await;
        assert!(!called.ok, "{name} {args}");
        assert!(
            called.output.contains("is missing or is not a string"),
            "{}",
            called.output
        );
    }
    assert_eq!(main_of(&pool, p).await, before, "nothing was written");
    let removed = run(
        tools::EDIT,
        json!({"path": "paper/main.tex", "old_text": "\\section{Introduction}\n", "new_text": ""}),
    )
    .await;
    assert!(removed.ok, "{}", removed.output);
    let text = git(&pool, p, &["show", "main:paper/main.tex"]).await;
    assert!(!text.contains("\\section{Introduction}"));
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

impl Shell for FakePod {
    async fn exec(
        &self,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        _limit: usize,
    ) -> Result<Raw, String> {
        assert!(script.contains("tectonic --untrusted"));
        assert_eq!(args, ["main.tex", "300"]);
        self.seen.lock().unwrap().push(stdin.unwrap().to_vec());
        let _go = self.gate.acquire().await.unwrap();
        let files: Vec<(&str, &[u8])> = if self.exit == "0" {
            vec![
                ("obleth-exit", b"0\n"),
                (
                    "obleth-log.txt",
                    b"Output written on main.xdv (3 pages, 9 bytes).\n",
                ),
                ("obleth.pdf", b"%PDF-1.5 a paper"),
            ]
        } else {
            vec![
                ("obleth-exit", b"1\n"),
                (
                    "obleth-stdout.txt",
                    b"error: main.tex:23: Undefined control sequence\n",
                ),
            ]
        };
        Ok(Raw {
            stdout: tar_of(&files),
            stderr: String::new(),
            code: Some(0),
            truncated: false,
        })
    }
}

/// The names in a tar the build sent.
fn names(tar: &[u8]) -> Vec<String> {
    let mut names: Vec<String> = build::untar(tar).into_keys().collect();
    names.sort();
    names
}

#[sqlx::test(migrations = "./migrations")]
async fn a_build_left_waiting_by_a_run_that_stopped_is_offered_again(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let first = start(&pool, &ana, p, "article").await;
    let second = start(&pool, &ana, p, "ieee").await;
    assert!(matches!(
        build::request(&pool, first.id, ana.who.id).await.unwrap(),
        build::Requested::Started { .. }
    ));
    assert_eq!(
        build::request(&pool, second.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    let app = app(&pool).await;
    let address = format!("/api/projects/{p}/papers/{}/build", second.id);
    let (_, state) = call(&app, &ana, "GET", &address, json!(null)).await;
    assert_eq!(state["build"]["status"], "waiting");

    // The replica running the first build is gone: its claim runs out.
    sqlx::query("UPDATE paper_builds SET claimed_until = NOW() - INTERVAL '1 minute' WHERE owner_id = $1 AND status = 'running'")
        .bind(ana.who.id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, state) = call(&app, &ana, "GET", &address, json!(null)).await;
    assert!(
        state["build"].is_null() || state["build"]["waiting"] == false,
        "nothing runs ahead of it, so it does not show as waiting: {state}"
    );
    // Asking again starts it, and it no longer waits.
    assert!(matches!(
        build::request(&pool, second.id, ana.who.id).await.unwrap(),
        build::Requested::Started { .. }
    ));
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM paper_build_queue WHERE owner_id = $1")
            .bind(ana.who.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn builds_run_one_at_a_time_and_each_paper_waits_its_turn(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let first = start(&pool, &ana, p, "article").await;
    let second = start(&pool, &ana, p, "ieee").await;
    let third = start(&pool, &ana, p, "acm").await;
    let files = Files::new(pool.clone(), None);
    let pod = FakePod {
        seen: Arc::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(0)),
        exit: "0",
    };

    // The first runs; the next two each wait, in the order asked for, and asking
    // again keeps a paper's place.
    let build::Requested::Started { run } =
        build::request(&pool, first.id, ana.who.id).await.unwrap()
    else {
        panic!("the first build starts");
    };
    assert_eq!(
        build::request(&pool, second.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    assert_eq!(
        build::request(&pool, third.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    assert_eq!(
        build::request(&pool, second.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    // Another person's build is theirs to run.
    assert!(matches!(
        build::request(&pool, first.id, ben.who.id).await.unwrap(),
        build::Requested::Started { .. }
    ));
    let waiting: Vec<Uuid> = sqlx::query_scalar(
        "SELECT paper_id FROM paper_build_queue WHERE owner_id = $1 ORDER BY requested_at",
    )
    .bind(ana.who.id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(waiting, [second.id, third.id]);

    // Ana's unsaved text goes over main in her build.
    let base = main_of(&pool, p).await;
    draft(
        &pool,
        &first,
        &ana,
        "paper/main.tex",
        &base,
        "\\documentclass{article}\\begin{document}Mine\\end{document}",
    )
    .await;
    let running = {
        let pod = pod.clone();
        let pool = pool.clone();
        let first = first.clone();
        let owner = ana.who.id;
        tokio::spawn(async move {
            build::execute(&pool, &first, owner, PaperBuild::Tectonic, &pod).await
        })
    };
    while pod.seen.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    let sent = pod.seen.lock().unwrap()[0].clone();
    assert_eq!(names(&sent), ["main.tex", "refs.bib"]);
    assert!(String::from_utf8_lossy(&build::untar(&sent)["main.tex"]).contains("Mine"));
    let app = app(&pool).await;
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", first.id),
        json!(null),
    )
    .await;
    assert_eq!(state["build"]["status"], "running");
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", third.id),
        json!(null),
    )
    .await;
    assert_eq!(state["build"]["status"], "waiting");
    assert_eq!(state["runningOther"], "Decode throughput");
    assert_eq!(
        state["canBuild"]["ok"], false,
        "this server has no workspaces"
    );
    pod.gate.add_permits(10);
    let outcome = running.await.unwrap();
    assert!(outcome.ok && outcome.drafts);
    assert_eq!(outcome.pages, Some(3));

    // Ending the run records it and starts the one that waited longest; the other
    // still waits.
    let next = build::finish(&pool, &files, first.id, ana.who.id, run, outcome)
        .await
        .unwrap();
    let (next_paper, next_run) = next.unwrap();
    assert_eq!(next_paper, second.id);
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", third.id),
        json!(null),
    )
    .await;
    assert_eq!(state["build"]["status"], "waiting");
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", first.id),
        json!(null),
    )
    .await;
    assert_eq!(state["build"]["status"], "done");
    assert_eq!(state["build"]["pages"], 3);
    assert_eq!(state["build"]["drafts"], true);
    // With her drafts over it, it is her PDF, not the PDF of main.
    assert_eq!(state["mainPdf"], Value::Null);
    let (status, headers, body) = raw_call(
        &app,
        &ana,
        &format!("/api/projects/{p}/papers/{}/pdf?build=mine", first.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/pdf");
    assert!(headers["content-disposition"]
        .to_str()
        .unwrap()
        .starts_with("inline"));
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    assert_eq!(body, b"%PDF-1.5 a paper");
    let (status, _, _) = raw_call(
        &app,
        &ben,
        &format!("/api/projects/{p}/papers/{}/pdf?build=mine", first.id),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "Ben has not built it");

    // A build of main as it is becomes the PDF of main, which everyone may read,
    // with the end of its log; then the last waiting build starts.
    let outcome = build::execute(&pool, &second, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(!outcome.drafts);
    let (last_paper, last_run) =
        build::finish(&pool, &files, second.id, ana.who.id, next_run, outcome)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(last_paper, third.id);
    let outcome = build::execute(&pool, &third, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(
        build::finish(&pool, &files, third.id, ana.who.id, last_run, outcome)
            .await
            .unwrap()
            .is_none()
    );
    let (status, _, body) = raw_call(
        &app,
        &ben,
        &format!("/api/projects/{p}/papers/{}/pdf?build=main", second.id),
    )
    .await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"%PDF-1.5 a paper".as_slice())
    );
    let (_, state) = call(
        &app,
        &ben,
        "GET",
        &format!("/api/projects/{p}/papers/{}/state", second.id),
        json!(null),
    )
    .await;
    assert_eq!(state["mainPdf"]["builtBy"], "Ana");
    assert!(state["mainPdf"]["logTail"]
        .as_str()
        .unwrap()
        .contains("Output written on main.xdv"));
    // Someone outside the project finds nothing at all.
    for path in [
        format!("/api/projects/{p}/papers/{}/pdf?build=main", second.id),
        format!("/api/projects/{p}/papers/{}/pdf?build=mine", first.id),
    ] {
        let (status, _, _) = raw_call(&app, &out, &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = call(
        &app,
        &out,
        "GET",
        &format!("/api/projects/{p}/papers/{}/state", third.id),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A failed build keeps its problems, and an old run's late answer is dropped.
    let failing = FakePod {
        seen: Arc::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(10)),
        exit: "1",
    };
    let build::Requested::Started { run } =
        build::request(&pool, second.id, ana.who.id).await.unwrap()
    else {
        panic!()
    };
    let outcome = build::execute(&pool, &second, ana.who.id, PaperBuild::Tectonic, &failing).await;
    assert!(!outcome.ok);
    build::finish(&pool, &files, second.id, ana.who.id, run, outcome)
        .await
        .unwrap();
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", second.id),
        json!(null),
    )
    .await;
    assert_eq!(state["build"]["status"], "failed");
    assert_eq!(state["build"]["problems"][0]["path"], "paper-2/main.tex");
    assert_eq!(state["build"]["problems"][0]["line"], 23);
    // Its log is the person's to read; main's build keeps its own.
    assert!(state["build"]["logTail"]
        .as_str()
        .unwrap()
        .contains("Undefined control sequence"));
    assert!(state["mainPdf"]["logTail"]
        .as_str()
        .unwrap()
        .contains("Output written on main.xdv"));
    let late = build::execute(&pool, &second, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(
        build::finish(&pool, &files, second.id, ana.who.id, run, late)
            .await
            .unwrap()
            .is_none()
    );
    let (_, state) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}/build", second.id),
        json!(null),
    )
    .await;
    assert_eq!(
        state["build"]["status"], "failed",
        "the late answer changed nothing"
    );

    // Asking to build where there are no workspaces says why.
    let (status, body) = call(
        &app,
        &ana,
        "POST",
        &format!("/api/projects/{p}/papers/{}/build", first.id),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("workspace"),
        "{body}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_build_builds_what_was_there_when_it_was_asked_for(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let first = start(&pool, &ana, p, "article").await;
    let second = start(&pool, &ana, p, "ieee").await;
    let files = Files::new(pool.clone(), None);
    let pod = FakePod {
        seen: Arc::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(10)),
        exit: "0",
    };
    let main_text =
        |tar: &[u8]| String::from_utf8_lossy(&build::untar(tar)["main.tex"]).into_owned();
    let asked = main_of(&pool, p).await;

    // Ana asks with one draft, then types on before the build reaches her pod.
    draft(&pool, &first, &ana, "paper/main.tex", &asked, "Asked for").await;
    let build::Requested::Started { run } =
        build::request(&pool, first.id, ana.who.id).await.unwrap()
    else {
        panic!("the first build starts");
    };
    draft(&pool, &first, &ana, "paper/main.tex", &asked, "Typed after").await;
    // Her second paper waits, as main is now, with no drafts of hers.
    assert_eq!(
        build::request(&pool, second.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    let outcome =
        build::execute_run(&pool, &first, ana.who.id, run, PaperBuild::Tectonic, &pod).await;
    assert_eq!(main_text(&pod.seen.lock().unwrap()[0]), "Asked for");
    assert!(outcome.ok && outcome.drafts);
    assert_eq!(outcome.main_sha.as_deref(), Some(asked.as_str()));

    // Main moves while the second waits; it still builds main as it was when asked.
    save(&pool, &ana, &first, &[]).await;
    assert_ne!(main_of(&pool, p).await, asked);
    let (next, next_run) = build::finish(&pool, &files, first.id, ana.who.id, run, outcome)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next, second.id);
    let outcome = build::execute_run(
        &pool,
        &second,
        ana.who.id,
        next_run,
        PaperBuild::Tectonic,
        &pod,
    )
    .await;
    assert!(outcome.ok && !outcome.drafts);
    assert_eq!(outcome.main_sha.as_deref(), Some(asked.as_str()));
    // What a build was asked for is not kept once it has run.
    build::finish(&pool, &files, second.id, ana.who.id, next_run, outcome)
        .await
        .unwrap();
    let kept: Value = sqlx::query_scalar(
        "SELECT source_drafts FROM paper_builds WHERE paper_id = $1 AND owner_id = $2",
    )
    .bind(first.id)
    .bind(ana.who.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kept, json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_running_build_keeps_its_claim_while_it_runs(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let build::Requested::Started { run } =
        build::request(&pool, paper.id, ana.who.id).await.unwrap()
    else {
        panic!("the build starts");
    };
    // A pod slow to start leaves the claim nearly spent; renewing extends it.
    sqlx::query(
        "UPDATE paper_builds SET claimed_until = NOW() + INTERVAL '1 second' WHERE run_id = $1",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    assert!(build::renew(&pool, paper.id, ana.who.id, run)
        .await
        .unwrap());
    let left: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM claimed_until - NOW())::float8 FROM paper_builds WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(left > 100.0, "{left}");
    // So asking again waits behind it rather than starting a second build.
    assert_eq!(
        build::request(&pool, paper.id, ana.who.id).await.unwrap(),
        build::Requested::Waiting
    );
    // A run that is no longer the running one is not renewed.
    assert!(!build::renew(&pool, paper.id, ana.who.id, Uuid::new_v4())
        .await
        .unwrap());
}

#[sqlx::test(migrations = "./migrations")]
async fn an_older_build_of_main_finishing_last_does_not_replace_the_newer_pdf(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let files = Files::new(pool.clone(), None);
    let pod = FakePod {
        seen: Arc::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(10)),
        exit: "0",
    };
    let older = main_of(&pool, p).await;
    // Ben asks for a build of main as it is.
    let build::Requested::Started { run: bens } =
        build::request(&pool, paper.id, ben.who.id).await.unwrap()
    else {
        panic!("Ben's build starts");
    };
    // Ana saves a change and builds main after it, and hers finishes first.
    draft(&pool, &paper, &ana, "paper/main.tex", &older, "Newer").await;
    save(&pool, &ana, &paper, &[]).await;
    let newer = main_of(&pool, p).await;
    let build::Requested::Started { run: anas } =
        build::request(&pool, paper.id, ana.who.id).await.unwrap()
    else {
        panic!("Ana's build starts");
    };
    let outcome =
        build::execute_run(&pool, &paper, ana.who.id, anas, PaperBuild::Tectonic, &pod).await;
    assert_eq!(outcome.main_sha.as_deref(), Some(newer.as_str()));
    build::finish(&pool, &files, paper.id, ana.who.id, anas, outcome)
        .await
        .unwrap();
    let outcome =
        build::execute_run(&pool, &paper, ben.who.id, bens, PaperBuild::Tectonic, &pod).await;
    assert_eq!(outcome.main_sha.as_deref(), Some(older.as_str()));
    build::finish(&pool, &files, paper.id, ben.who.id, bens, outcome)
        .await
        .unwrap();
    let shown: String = sqlx::query_scalar(
        "SELECT f.main_sha FROM project_papers pp JOIN paper_pdfs f ON f.id = pp.main_pdf_id WHERE pp.id = $1",
    )
    .bind(paper.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        shown, newer,
        "the older build did not replace the newer PDF"
    );
    // Ben still has his own build's PDF.
    let (status, _, _) = raw_call(
        &app(&pool).await,
        &ben,
        &format!("/api/projects/{p}/papers/{}/pdf?build=mine", paper.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn comments_keep_their_words_and_their_writers(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let app = app(&pool).await;
    let path = format!("/api/projects/{p}/papers/{}/comments", paper.id);
    let (status, first) = call(&app, &ana, "POST", &path, json!({
        "path": "paper/main.tex", "quote": "what was run", "prefix": "Describe", "suffix": "andhow,",
        "position": 412, "line": 23, "body": "Say which runs.",
    })).await;
    assert_eq!(status, StatusCode::CREATED);
    let c = &first["comment"];
    assert_eq!(
        (
            c["quote"].as_str(),
            c["prefix"].as_str(),
            c["line"].as_i64()
        ),
        (Some("what was run"), Some("Describe"), Some(23))
    );
    assert_eq!(c["author"]["name"], "Ana");
    assert_eq!(c["madeBy"], "person");
    let id = c["id"].as_str().unwrap().to_owned();

    // Ben replies and resolves; he may not change or delete Ana's words.
    let (status, reply) = call(
        &app,
        &ben,
        "POST",
        &path,
        json!({"parentId": id, "body": "Runs 1 to 4."}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(reply["comment"]["path"], "paper/main.tex");
    let (status, _) = call(
        &app,
        &ben,
        "PATCH",
        &format!("{path}/{id}"),
        json!({"body": "Changed"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, &ben, "DELETE", &format!("{path}/{id}"), json!(null)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, resolved) = call(
        &app,
        &ben,
        "PATCH",
        &format!("{path}/{id}"),
        json!({"resolved": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resolved["comment"]["resolvedBy"]["name"], "Ben");
    let (status, edited) = call(
        &app,
        &ana,
        "PATCH",
        &format!("{path}/{id}"),
        json!({"body": "Say which runs, by number."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(edited["comment"]["editedAt"].is_string());
    let (_, list) = call(&app, &ben, "GET", &path, json!(null)).await;
    assert_eq!(list["comments"].as_array().unwrap().len(), 2);
    assert_eq!(list["comments"][0]["mine"], false);
    // Nobody outside the project reads or writes them.
    let (status, _) = call(&app, &out, "GET", &path, json!(null)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        &out,
        "POST",
        &path,
        json!({"path": "paper/main.tex", "body": "Hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A comment is up to 2,000 characters, and on a file of the paper.
    let long = "x".repeat(comments::MAX_BODY + 1);
    let (status, _) = call(
        &app,
        &ana,
        "POST",
        &path,
        json!({"path": "paper/main.tex", "body": long}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        &ana,
        "POST",
        &path,
        json!({"path": "../main.tex", "body": "Hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Up to 500 in open threads; resolving one makes room.
    sqlx::query("INSERT INTO paper_comments (id, paper_id, path, body, author_id) SELECT gen_random_uuid(), $1, 'paper/main.tex', 'n', $2 FROM generate_series(1, 500)")
        .bind(paper.id)
        .bind(ana.who.id)
        .execute(&pool)
        .await
        .unwrap();
    let full = comments::add(
        &pool,
        &paper,
        ana.who.id,
        NewComment {
            path: Some("paper/main.tex".into()),
            body: "One more".into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(full.unwrap_err().0, StatusCode::CONFLICT);
    let one: Uuid = sqlx::query_scalar(
        "SELECT id FROM paper_comments WHERE paper_id = $1 AND body = 'n' LIMIT 1",
    )
    .bind(paper.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    comments::change(
        &pool,
        &paper,
        ben.who.id,
        one,
        CommentChange {
            resolved: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    comments::add(
        &pool,
        &paper,
        ana.who.id,
        NewComment {
            path: Some("paper/main.tex".into()),
            body: "One more".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Deleting a thread's first comment takes its replies.
    let (status, _) = call(&app, &ana, "DELETE", &format!("{path}/{id}"), json!(null)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM paper_comments WHERE body LIKE 'Runs%'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn the_paper_routes_list_rename_and_remove(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[]).await;
    let app = app(&pool).await;
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &format!("/api/projects/{p}/papers"),
        json!({"title": "Decode throughput", "template": "ieee"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = made["paper"]["id"].as_str().unwrap().to_owned();
    let (status, _) = call(
        &app,
        &out,
        "POST",
        &format!("/api/projects/{p}/papers"),
        json!({"title": "X", "template": "ieee"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers"),
        json!(null),
    )
    .await;
    assert_eq!(list["papers"].as_array().unwrap().len(), 1);
    assert_eq!(list["templates"].as_array().unwrap().len(), 3);
    let (_, read) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{id}"),
        json!(null),
    )
    .await;
    assert_eq!(read["files"].as_array().unwrap().len(), 2);
    assert_eq!(read["files"][0]["kind"], "text");
    assert_eq!(read["canBuild"]["ok"], false);
    let (status, renamed) = call(
        &app,
        &ana,
        "PATCH",
        &format!("/api/projects/{p}/papers/{id}"),
        json!({"title": "Decode throughput at scale"}),
    )
    .await;
    assert_eq!(
        (status, renamed["paper"]["title"].as_str()),
        (StatusCode::OK, Some("Decode throughput at scale"))
    );
    let (status, _) = call(
        &app,
        &ana,
        "DELETE",
        &format!("/api/projects/{p}/papers/{id}?others=0"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Its files stay in the code.
    assert!(git(&pool, p, &["ls-tree", "-r", "--name-only", "main"])
        .await
        .contains("paper/main.tex"));
    let (status, _) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{id}"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Removing a paper deletes everyone's unsaved drafts in it, so it holds only for the
/// number of other people the remover was shown, and is refused with the names when
/// that changed.
#[sqlx::test(migrations = "./migrations")]
async fn removing_a_paper_names_whose_unsaved_drafts_go(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let cat = person(&pool, "Cat").await;
    let p = project(&pool, &ana, &[&ben, &cat]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let app = app(&pool).await;
    let path = format!("/api/projects/{p}/papers/{}", paper.id);
    draft(&pool, &paper, &ana, "paper/main.tex", &base, "mine\n").await;
    draft(&pool, &paper, &ben, "paper/main.tex", &base, "ben's\n").await;
    draft(&pool, &paper, &ben, "paper/refs.bib", &base, "ben's\n").await;
    let (_, state) = call(&app, &ana, "GET", &format!("{path}/state"), json!(null)).await;
    assert_eq!(state["othersPeople"].as_array().unwrap().len(), 1);
    assert_eq!(state["othersPeople"][0]["name"], "Ben");
    let drafts = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM paper_drafts")
            .fetch_one(&pool)
            .await
            .unwrap()
    };

    // Without the number, or with one that is out of date, nothing goes.
    for query in ["", "?others=0"] {
        let (status, body) =
            call(&app, &ana, "DELETE", &format!("{path}{query}"), json!(null)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{query}");
        assert_eq!(body["error"]["code"], paper::OTHERS_DRAFTS);
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Ben has unsaved changes"));
    }
    // Cat starts typing after Ana was shown one name.
    draft(&pool, &paper, &cat, "paper/main.tex", &base, "cat's\n").await;
    let (status, body) = call(
        &app,
        &ana,
        "DELETE",
        &format!("{path}?others=1"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Ben and Cat have unsaved changes"));
    assert_eq!(drafts().await, 4);

    let (status, _) = call(
        &app,
        &ana,
        "DELETE",
        &format!("{path}?others=2"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(drafts().await, 0);
}

/// The build script itself, run on this machine as a workspace pod would run it, with
/// a real Tectonic: set OBLETH_CHAT_TEST_TECTONIC to the folder that holds the binary.
/// The pod's paths become a temporary folder's, and OBLETH_CHAT_TEST_TECTONIC_CACHE
/// may name a package cache to keep between runs. Where this machine's kernel has
/// Landlock the build runs confined as in a pod, also reading the folder TeX is in;
/// where it has none, it runs unconfined (see `landlock`).
struct LocalPod {
    root: tempfile::TempDir,
    bin: String,
    /// The time limit in seconds, in place of the one the build asks for.
    seconds: Option<&'static str>,
}

impl Shell for LocalPod {
    async fn exec(
        &self,
        script: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<Raw, String> {
        use tokio::io::AsyncWriteExt;
        let root = self.root.path().display().to_string();
        // OBLETH_CHAT_TEST_TECTONIC_CACHE keeps the packages between runs.
        let cache = std::env::var("OBLETH_CHAT_TEST_TECTONIC_CACHE")
            .unwrap_or_else(|_| format!("{root}/.cache/tectonic"));
        // TeX lives outside /usr here: the confined build may read it too.
        let tex = std::fs::canonicalize(format!("{}/../..", self.bin))
            .map_err(|e| e.to_string())?
            .display()
            .to_string();
        let confine = format!("'{}'", build::CONFINE);
        let jail = "/bin/sh \"$b/jail\" \"$b\" \"$1\"";
        let script = script
            .replace(&confine, &format!("{confine} ro:{tex}"))
            .replace(jail, &format!("{jail} ro:{tex}"))
            .replace("PATH=/usr/local/bin:", &format!("PATH={}:", self.bin))
            .replace(build::CACHE, &cache)
            .replace("/workspace/", &format!("{root}/"));
        let dir = format!("{root}/.obleth-papers/paper");
        let mut args = args.to_vec();
        if let Some(seconds) = self.seconds {
            args[1] = seconds;
        }
        // Where this machine can confine nothing, the build runs as an administrator
        // could let it, so the rest is still tested.
        args.push(if confinement() == "none" {
            "unconfined"
        } else {
            "confined"
        });
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "mkdir -p '{dir}' && cd '{dir}' || exit 1\n{script}"
            ))
            .arg("sh")
            .args(args)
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

/// How a build is confined on this machine, as the build script decides it:
/// "namespaces", "Landlock" or "none".
fn confinement() -> &'static str {
    let dir = tempfile::tempdir().unwrap();
    let namespaces = std::process::Command::new("unshare")
        .args(["-Urmn", "-pf", "--kill-child", "/bin/sh", "-c"])
        .arg("mount -t tmpfs obleth \"$1\"")
        .arg("sh")
        .arg(dir.path())
        .output()
        .is_ok_and(|out| out.status.success());
    let landlock = || {
        std::process::Command::new("python3")
            .args(["-I", "-S", "-c", build::CONFINE, "/", "--", "true"])
            .output()
            .is_ok_and(|out| out.status.success())
    };
    if namespaces {
        "namespaces"
    } else if landlock() {
        "Landlock"
    } else {
        "none"
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn the_build_script_builds_each_skeleton_with_tectonic(pool: PgPool) {
    let Ok(bin) = std::env::var("OBLETH_CHAT_TEST_TECTONIC") else {
        eprintln!("Skipping: set OBLETH_CHAT_TEST_TECTONIC to the folder holding tectonic");
        return;
    };
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let pod = LocalPod {
        root: tempfile::tempdir().unwrap(),
        bin,
        seconds: None,
    };
    for template in ["article", "acm", "ieee"] {
        let paper = start(&pool, &ana, p, template).await;
        let outcome = build::execute(&pool, &paper, ana.who.id, PaperBuild::Tectonic, &pod).await;
        assert!(
            outcome.ok,
            "{template}: {:?} {}",
            outcome.error, outcome.log_tail
        );
        assert_eq!(outcome.pages, Some(1), "{template}");
        assert!(outcome.pdf.unwrap().starts_with(b"%PDF-"));
        assert!(!outcome
            .problems
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["severity"] == "error"));
    }
    // A mistake and a citation that is not in the bibliography come back on their lines.
    let paper = start(&pool, &ana, p, "article").await;
    let base = main_of(&pool, p).await;
    let text = git(
        &pool,
        p,
        &["show", &format!("main:{}/main.tex", paper.folder)],
    )
    .await;
    let cited = text.replace(
        "Describe what was run",
        "Describe~\\cite{nobody2020} what was run",
    );
    draft(&pool, &paper, &ana, &paper.main_path(), &base, &cited).await;
    let outcome = build::execute(&pool, &paper, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(outcome.ok && outcome.drafts);
    let problems = outcome.problems.as_array().unwrap();
    assert!(
        problems.iter().any(
            |p| p["message"] == "Citation `nobody2020' on page 1 undefined"
                && p["line"] == 23
                && p["path"] == paper.main_path().as_str()
        ),
        "{problems:?}"
    );
    let broken = text.replace(
        "Describe what was run",
        "\\badcommand Describe what was run",
    );
    draft(&pool, &paper, &ana, &paper.main_path(), &base, &broken).await;
    let outcome = build::execute(&pool, &paper, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(!outcome.ok && outcome.pdf.is_none());
    let first = &outcome.problems.as_array().unwrap()[0];
    assert_eq!(
        (first["severity"].as_str(), first["line"].as_i64()),
        (Some("error"), Some(23))
    );
    assert_eq!(first["message"], "Undefined control sequence");
}

/// A stand-in pod with TeX Live: set OBLETH_CHAT_TEST_TEXLIVE to the folder that holds
/// its programs (latexmk, pdflatex, biber…). None when it is not set.
fn texlive_pod(seconds: Option<&'static str>) -> Option<LocalPod> {
    let Ok(bin) = std::env::var("OBLETH_CHAT_TEST_TEXLIVE") else {
        eprintln!("Skipping: set OBLETH_CHAT_TEST_TEXLIVE to the folder holding latexmk");
        return None;
    };
    Some(LocalPod {
        root: tempfile::tempdir().unwrap(),
        bin,
        seconds,
    })
}

/// Puts `files` (path in the paper's folder, text) in Ana's drafts of `paper` and
/// builds it with latexmk in `pod`.
async fn build_drafts(
    pool: &PgPool,
    ana: &Person,
    paper: &paper::Paper,
    pod: &LocalPod,
    files: &[(&str, &str)],
) -> build::Outcome {
    let base = main_of(pool, paper.project_id).await;
    for (path, text) in files {
        let path = format!("{}/{path}", paper.folder);
        draft(pool, paper, ana, &path, &base, text).await;
    }
    build::execute(pool, paper, ana.who.id, PaperBuild::Latexmk, pod).await
}

fn problems(outcome: &build::Outcome) -> Vec<(String, Option<i64>, String, String)> {
    outcome
        .problems
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["path"].as_str().unwrap_or("").to_owned(),
                p["line"].as_i64(),
                p["severity"].as_str().unwrap().to_owned(),
                p["message"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn the_build_script_builds_each_skeleton_with_latexmk(pool: PgPool) {
    let Some(pod) = texlive_pod(None) else {
        return;
    };
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    for template in ["article", "acm", "ieee"] {
        let paper = start(&pool, &ana, p, template).await;
        let outcome = build::execute(&pool, &paper, ana.who.id, PaperBuild::Latexmk, &pod).await;
        assert!(
            outcome.ok,
            "{template}: {:?} {}",
            outcome.error, outcome.log_tail
        );
        assert_eq!(outcome.pages, Some(1), "{template}");
        assert!(outcome.pdf.as_ref().unwrap().starts_with(b"%PDF-"));
        // A new paper starts without a warning.
        assert_eq!(problems(&outcome), [], "{template}");
        // The build says how it was confined, as this machine allows.
        let how = match confinement() {
            "none" => "Not confined: allowed by OBLETH_CHAT_PAPER_BUILD_UNCONFINED".to_owned(),
            how => format!("Confined: {how}"),
        };
        assert!(outcome.log_tail.contains(&how), "{}", outcome.log_tail);
        // Built again, from a fresh folder, it is the same paper.
        let again = build::execute(&pool, &paper, ana.who.id, PaperBuild::Latexmk, &pod).await;
        assert!(
            again.ok && again.pages == Some(1),
            "{template}: {:?}",
            again.error
        );
    }

    // The main file's first lines choose XeLaTeX or LuaLaTeX.
    for (comment, engine) in [
        ("% !TEX program = xelatex", "xelatex"),
        ("%!TeX program=LuaLaTeX", "lualatex"),
    ] {
        let paper = start(&pool, &ana, p, "article").await;
        let text = git(
            &pool,
            p,
            &["show", &format!("main:{}/main.tex", paper.folder)],
        )
        .await;
        let main = format!("{comment}\n{text}");
        let outcome = build_drafts(&pool, &ana, &paper, &pod, &[("main.tex", &main)]).await;
        assert!(
            outcome.ok,
            "{engine}: {:?} {}",
            outcome.error, outcome.log_tail
        );
        assert!(
            outcome
                .log_tail
                .contains(&format!("applying rule '{engine}'")),
            "{engine}: {}",
            outcome.log_tail
        );
        assert_eq!(problems(&outcome), [], "{engine}");
    }

    // A mistake in an included file comes back with that file and its line.
    let paper = start(&pool, &ana, p, "article").await;
    let text = git(
        &pool,
        p,
        &["show", &format!("main:{}/main.tex", paper.folder)],
    )
    .await;
    let main = text.replace(
        "\\section{Method}",
        "\\input{sections/method}\n\\section{Method}",
    );
    let outcome = build_drafts(
        &pool,
        &ana,
        &paper,
        &pod,
        &[
            ("main.tex", &main),
            (
                "sections/method.tex",
                "Some text.\n\nHere \\badcommand is wrong.\n",
            ),
        ],
    )
    .await;
    assert!(!outcome.ok && outcome.pdf.is_none());
    assert_eq!(outcome.error, None);
    assert_eq!(
        problems(&outcome)[0],
        (
            format!("{}/sections/method.tex", paper.folder),
            Some(3),
            "error".to_owned(),
            "Undefined control sequence.".to_owned()
        )
    );

    // Citations and references that are not there, and an overfull line, are warnings
    // on their lines, in the file they are in.
    let main = main.replace(
        "Describe what was run",
        "Describe~\\cite{nobody2020} and \\ref{fig:none} what was run",
    );
    let outcome = build_drafts(
        &pool,
        &ana,
        &paper,
        &pod,
        &[
            ("main.tex", &main),
            (
                "sections/method.tex",
                "Some text.\n\n\\noindent\\hbox to 1.5\\textwidth{a box wider than the text}\n\nMore.\n",
            ),
        ],
    )
    .await;
    assert!(outcome.ok && outcome.drafts, "{:?}", outcome.error);
    let found = problems(&outcome);
    let main_path = paper.main_path();
    for message in [
        "Citation `nobody2020' on page 1 undefined",
        "Reference `fig:none' on page 1 undefined",
    ] {
        assert!(
            found.contains(&(
                main_path.clone(),
                Some(24),
                "warning".to_owned(),
                message.to_owned()
            )),
            "{found:?}"
        );
    }
    assert!(
        found.iter().any(|(path, line, _, message)| path
            == &format!("{}/sections/method.tex", paper.folder)
            && *line == Some(3)
            && message.starts_with("Overfull \\hbox")),
        "{found:?}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_latexmk_build_writes_only_in_its_folders_and_runs_nothing(pool: PgPool) {
    let Some(pod) = texlive_pod(None) else {
        return;
    };
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let root = pod.root.path().display().to_string();
    // A file of the person's elsewhere in the workspace.
    std::fs::write(format!("{root}/notes.tex"), "\\typeout{NOTES-WERE-READ}\n").unwrap();
    // The build runs in .obleth-papers/<paper>/build.*/src, four folders below the
    // workspace.
    let marks = |name: &str| std::path::Path::new(&format!("{root}/{name}")).exists();
    for (engine, first) in [
        ("pdflatex", ""),
        ("xelatex", "% !TEX program = xelatex\n"),
        ("lualatex", "% !TeX program = lualatex\n"),
    ] {
        let paper = start(&pool, &ana, p, "article").await;
        let doc = |body: &str| {
            format!("{first}\\documentclass{{article}}\n\\begin{{document}}\n{body}\nText.\n\\end{{document}}\n")
        };
        // Writing by an absolute path, or above the sources, stops the build.
        for (name, target) in [
            ("abs", format!("{root}/written-{engine}.tex")),
            ("up", format!("../../../../written-up-{engine}.tex")),
            ("home", "../home/written.tex".to_owned()),
        ] {
            let outcome = build_drafts(
                &pool,
                &ana,
                &paper,
                &pod,
                &[(
                    "main.tex",
                    &doc(&format!(
                        "\\newwrite\\w\\immediate\\openout\\w={target}\\immediate\\write\\w{{x}}\\immediate\\closeout\\w"
                    )),
                )],
            )
            .await;
            assert!(!outcome.ok, "{engine} {name}");
            assert!(
                problems(&outcome)[0].3.starts_with("I can't write on file"),
                "{engine} {name}: {:?}",
                problems(&outcome)
            );
        }
        assert!(!marks(&format!("written-{engine}.tex")));
        assert!(!marks(&format!("written-up-{engine}.tex")));
        // Writing in its own folder is fine.
        let outcome = build_drafts(
            &pool,
            &ana,
            &paper,
            &pod,
            &[(
                "main.tex",
                &doc("\\newwrite\\w\\immediate\\openout\\w=notes.out\\immediate\\write\\w{x}\\immediate\\closeout\\w"),
            )],
        )
        .await;
        assert!(
            outcome.ok,
            "{engine}: {:?} {}",
            outcome.error, outcome.log_tail
        );
        // No command runs, by \write18, by a pipe or from Lua.
        let lua = if engine == "lualatex" {
            format!("\\directlua{{os.execute('touch {root}/ran-lua') io.popen('touch {root}/ran-popen')}}")
        } else {
            String::new()
        };
        let outcome = build_drafts(
            &pool,
            &ana,
            &paper,
            &pod,
            &[(
                "main.tex",
                &doc(&format!(
                    "\\immediate\\write18{{touch {root}/ran-write18}}{lua}\\input|\"touch {root}/ran-pipe\""
                )),
            )],
        )
        .await;
        assert!(!outcome.ok, "{engine}");
        for mark in ["ran-write18", "ran-lua", "ran-popen", "ran-pipe"] {
            assert!(!marks(mark), "{engine}: {mark}");
        }
        // TeX Live 2026 made openin_any a no-op; Landlock keeps the person's other
        // files from a paper, by a path above its folder or from the root.
        if confinement() != "none" {
            for path in [
                "../../../../notes.tex".to_owned(),
                format!("{root}/notes.tex"),
            ] {
                let outcome = build_drafts(
                    &pool,
                    &ana,
                    &paper,
                    &pod,
                    &[("main.tex", &doc(&format!("\\input{{{path}}}")))],
                )
                .await;
                assert!(
                    !outcome.ok && !outcome.log_tail.contains("NOTES-WERE-READ"),
                    "{engine} {path}"
                );
            }
        } else {
            eprintln!("Nothing confines a build on this machine: reading is not checked");
        }
    }

    // latexmk reads no rc file, so one in the paper's folder runs nothing.
    let paper = start(&pool, &ana, p, "article").await;
    let rc = format!("system('touch {root}/ran-rc');\n");
    let text = git(
        &pool,
        p,
        &["show", &format!("main:{}/main.tex", paper.folder)],
    )
    .await;
    let outcome = build_drafts(
        &pool,
        &ana,
        &paper,
        &pod,
        &[("main.tex", &text), (".latexmkrc", &rc), ("latexmkrc", &rc)],
    )
    .await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert!(!marks("ran-rc"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_latexmk_build_stops_at_its_time_limit_and_the_next_starts_clean(pool: PgPool) {
    let Some(pod) = texlive_pod(Some("8")) else {
        return;
    };
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let paper = start(&pool, &ana, p, "article").await;
    let text = git(
        &pool,
        p,
        &["show", &format!("main:{}/main.tex", paper.folder)],
    )
    .await;
    let looping = text.replace("\\maketitle", "\\maketitle\n\\def\\again{\\again}\\again");
    let outcome = build_drafts(&pool, &ana, &paper, &pod, &[("main.tex", &looping)]).await;
    assert!(!outcome.ok);
    assert_eq!(
        outcome.error.as_deref(),
        Some("The build took longer than 5 minutes and was stopped")
    );
    let outcome = build_drafts(&pool, &ana, &paper, &pod, &[("main.tex", &text)]).await;
    assert!(outcome.ok, "{:?} {}", outcome.error, outcome.log_tail);
    assert_eq!(problems(&outcome), []);
}
