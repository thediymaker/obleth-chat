//! Slides end to end, against real PostgreSQL and git: starting a Beamer or a Marp deck
//! beside papers, what the Paper tab is told about each, the figures a Marp deck shows
//! read as the signed-in person, numbers tied to research runs checked over main and
//! each person's own drafts, and the part of a project chat's system text about them.
//! Requires a disposable DATABASE_URL.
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
        repo::{self, Repo},
        workspace::{Raw, Shell},
    },
    config::PaperBuild,
    paper::{self, build, NewPaper, SaveInput},
    AppState,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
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

fn from_template(title: &str, template: &str) -> NewPaper {
    NewPaper {
        title: title.into(),
        template: Some(template.into()),
        folder: None,
        main: None,
        text: None,
        references: None,
    }
}

async fn deck(pool: &PgPool, who: &Person, project: Uuid, format: &str) -> paper::Paper {
    paper::create_as(
        pool,
        &who.who,
        project,
        true,
        from_template("Decode throughput", format),
    )
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_marp_deck_takes_an_svg_figure_and_a_beamer_deck_does_not(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();
    let beamer = deck(&pool, &ana, p, "beamer").await;
    let err = paper::add_figure(
        &pool,
        &ana.who,
        &beamer,
        "slides/figures/plot.svg",
        svg.clone(),
    )
    .await
    .unwrap_err();
    assert!(err.1.starts_with("LaTeX cannot place an SVG"), "{}", err.1);
    let marp = deck(&pool, &ana, p, "marp").await;
    let added = paper::add_figure(
        &pool,
        &ana.who,
        &marp,
        &format!("{}/figures/plot.svg", marp.folder),
        svg,
    )
    .await
    .unwrap();
    assert_eq!(added["path"], format!("{}/figures/plot.svg", marp.folder));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_marp_deck_takes_gif_and_webp_and_refuses_a_pdf_with_what_to_do(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let app = app(&pool).await;
    let marp = deck(&pool, &ana, p, "marp").await;
    let gif = b"GIF89a\x01\0\x01\0rest".to_vec();
    let webp = b"RIFF\x10\0\0\0WEBPVP8 rest".to_vec();
    for (name, bytes, says) in [
        (
            "plot.pdf",
            &b"%PDF-1.5 a figure"[..],
            "A slide cannot show a PDF. Save the figure as a PNG or SVG and add that.",
        ),
        ("plot.eps", &b"%!PS-Adobe-3.0 EPSF-3.0"[..], "An EPS figure"),
        ("plot.gif", &b"<svg/>"[..], "This file is not a GIF image"),
        (
            "plot.webp",
            &b"RIFF\0\0\0\0WAVE"[..],
            "This file is not a WebP image",
        ),
        (
            "plot.bmp",
            &b"BM"[..],
            "A figure is a PNG, JPEG, GIF, WebP or SVG file",
        ),
    ] {
        let err = paper::add_figure(
            &pool,
            &ana.who,
            &marp,
            &format!("{}/figures/{name}", marp.folder),
            bytes.to_vec(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST, "{name}");
        assert!(err.1.starts_with(says), "{name}: {}", err.1);
    }
    let figures = format!("/api/projects/{p}/papers/{}/figures?path=", marp.id);
    for (name, bytes, content_type) in [
        ("plot.gif", gif, "image/gif"),
        ("plot.webp", webp, "image/webp"),
    ] {
        let path = format!("{}/figures/{name}", marp.folder);
        let added = paper::add_figure(&pool, &ana.who, &marp, &path, bytes.clone())
            .await
            .unwrap();
        assert_eq!(added["path"], path);
        let (status, headers, read) = raw_call(&app, &ana, &format!("{figures}{path}")).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(headers["content-type"], content_type);
        assert_eq!(read, bytes);
    }
    // The paper's files list them as figures.
    let (_, read) = call(
        &app,
        &ana,
        "GET",
        &format!("/api/projects/{p}/papers/{}", marp.id),
        json!(null),
    )
    .await;
    let kinds: Vec<(String, String)> = read["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().to_owned(),
                f["kind"].as_str().unwrap().to_owned(),
            )
        })
        .filter(|(path, _)| path.ends_with(".gif") || path.ends_with(".webp"))
        .collect();
    assert_eq!(
        kinds,
        [
            (
                format!("{}/figures/plot.gif", marp.folder),
                "figure".to_owned()
            ),
            (
                format!("{}/figures/plot.webp", marp.folder),
                "figure".to_owned()
            )
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn slides_start_from_a_beamer_or_a_marp_deck_beside_papers(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let beamer = deck(&pool, &ana, p, "beamer").await;
    assert_eq!(
        (
            beamer.kind.as_str(),
            beamer.format.as_deref(),
            beamer.folder.as_str(),
            beamer.main_file.as_str()
        ),
        ("slides", Some("beamer"), "slides", "main.tex")
    );
    let marp = deck(&pool, &ana, p, "marp").await;
    assert_eq!(
        (
            marp.format.as_deref(),
            marp.folder.as_str(),
            marp.main_file.as_str(),
            marp.is_marp()
        ),
        (Some("marp"), "slides-2", "slides.md", true)
    );
    let files = git(&pool, p, &["ls-tree", "-r", "--name-only", "main"]).await;
    assert_eq!(
        files.trim(),
        "slides-2/figures/placeholder.svg\nslides-2/slides.md\nslides/main.tex"
    );
    let log = git(&pool, p, &["log", "--format=%s|%an", "main"]).await;
    assert_eq!(
        log.trim(),
        "Start the slides “Decode throughput” from a Marp deck|Ana\nStart the slides “Decode throughput” from a Beamer deck|Ana"
    );
    let text = git(&pool, p, &["show", "main:slides-2/slides.md"]).await;
    assert!(text.starts_with("---\nmarp: true\n"), "{text}");
    assert!(text.contains("![w:560](figures/placeholder.svg)"));
    let text = git(&pool, p, &["show", "main:slides/main.tex"]).await;
    assert!(text.starts_with("\\documentclass[aspectratio=169]{beamer}"));

    // A paper's start takes a paper's templates only, and slides a deck's.
    let wrong = paper::create(&pool, &ana.who, p, from_template("X", "marp")).await;
    assert_eq!(wrong.unwrap_err().0, StatusCode::BAD_REQUEST);
    let wrong = paper::create_as(&pool, &ana.who, p, true, from_template("X", "acm")).await;
    assert_eq!(wrong.unwrap_err().0, StatusCode::BAD_REQUEST);

    // Slides from a file already in the project: .tex is Beamer, .md is Marp; a paper
    // takes no .md.
    let from_file = |main: &str| NewPaper {
        title: "Talk".into(),
        template: None,
        folder: None,
        main: Some(main.into()),
        text: None,
        references: None,
    };
    let md = paper::create(&pool, &ana.who, p, from_file("slides-2/slides.md")).await;
    assert_eq!(md.unwrap_err().0, StatusCode::BAD_REQUEST);
    let taken = paper::create_as(&pool, &ana.who, p, true, from_file("slides-2/slides.md")).await;
    assert_eq!(taken.unwrap_err().0, StatusCode::CONFLICT, "already slides");

    // Ten papers and slides together, whichever they are.
    for n in 3..=10 {
        paper::create(
            &pool,
            &ana.who,
            p,
            from_template(&format!("P{n}"), "article"),
        )
        .await
        .unwrap();
    }
    let over = paper::create_as(&pool, &ana.who, p, true, from_template("S11", "marp")).await;
    let refused = over.unwrap_err();
    assert_eq!(refused.0, StatusCode::CONFLICT);
    assert!(
        refused.1.contains("10 papers and slides together"),
        "{}",
        refused.1
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn the_routes_start_slides_and_a_marp_deck_is_never_built(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[]).await;
    let app = app(&pool).await;
    let papers = format!("/api/projects/{p}/papers");
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "Decode throughput", "kind": "slides", "template": "marp"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        (&made["paper"]["kind"], &made["paper"]["format"]),
        (&json!("slides"), &json!("marp"))
    );
    let id = made["paper"]["id"].as_str().unwrap().to_owned();
    let (status, _) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "X", "kind": "poster", "template": "marp"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Without a kind it is a paper, as before.
    let (status, made) = call(
        &app,
        &ana,
        "POST",
        &papers,
        json!({"title": "Paper", "template": "article"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        (&made["paper"]["kind"], &made["paper"]["format"]),
        (&json!("paper"), &Value::Null)
    );

    let (_, list) = call(&app, &ana, "GET", &papers, json!(null)).await;
    assert_eq!(list["papers"].as_array().unwrap().len(), 2);
    assert_eq!(
        list["decks"],
        json!([{"id": "beamer", "name": "a Beamer deck"}, {"id": "marp", "name": "a Marp deck"}])
    );
    let (_, read) = call(&app, &ana, "GET", &format!("{papers}/{id}"), json!(null)).await;
    let files: Vec<(&str, &str)> = read["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["path"].as_str().unwrap(), f["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        files,
        [
            ("slides/figures/placeholder.svg", "figure"),
            ("slides/slides.md", "text")
        ]
    );
    assert_eq!(read["build"], Value::Null);
    assert_eq!(read["canBuild"]["ok"], false);
    assert!(read["canBuild"]["reason"]
        .as_str()
        .unwrap()
        .contains("drawn in your browser"));
    let (status, refused) = call(
        &app,
        &ana,
        "POST",
        &format!("{papers}/{id}/build"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let (status, _) = call(
        &app,
        &out,
        "POST",
        &format!("{papers}/{id}/build"),
        json!(null),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_marp_deck_is_written_drafted_and_saved_like_a_paper(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let marp = deck(&pool, &ana, p, "marp").await;
    let base = main_of(&pool, p).await;
    let path = marp.main_path();
    let text = git(&pool, p, &["show", &format!("main:{path}")]).await;
    let changed = text.replace("# What was measured", "# What we measured");
    paper::keep_draft(&pool, &marp, ana.who.id, &path, &base, &changed)
        .await
        .unwrap();
    paper::save_drafts(&pool, &ana.who, &marp, SaveInput::default())
        .await
        .unwrap();
    let saved = git(&pool, p, &["show", &format!("main:{path}")]).await;
    assert!(saved.contains("# What we measured"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_decks_figures_are_read_as_the_person_from_its_folder_only(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let app = app(&pool).await;
    let marp = deck(&pool, &ana, p, "marp").await;
    deck(&pool, &ana, p, "marp").await;
    let figures = format!("/api/projects/{p}/papers/{}/figures?path=", marp.id);

    let (status, headers, bytes) = raw_call(
        &app,
        &ben,
        &format!("{figures}slides/figures/placeholder.svg"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.starts_with(b"<svg"));
    let header = |name: &str| headers[name].to_str().unwrap().to_owned();
    assert_eq!(header("content-type"), "image/svg+xml");
    assert_eq!(
        header("content-disposition"),
        "attachment; filename=\"figure.svg\""
    );
    assert_eq!(
        header("content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(header("cache-control"), "private, no-store");

    // Another deck's folder, a way out of the folder, a file that is not an image,
    // one that is not there, and someone outside the project.
    for (path, expected) in [
        ("slides-2/figures/placeholder.svg", StatusCode::BAD_REQUEST),
        (
            "slides/../slides-2/figures/placeholder.svg",
            StatusCode::BAD_REQUEST,
        ),
        ("slides/slides.md", StatusCode::BAD_REQUEST),
        ("slides/figures/none.png", StatusCode::NOT_FOUND),
    ] {
        let (status, _, _) = raw_call(&app, &ana, &format!("{figures}{path}")).await;
        assert_eq!(status, expected, "{path}");
    }
    let (status, _, _) = raw_call(
        &app,
        &out,
        &format!("{figures}slides/figures/placeholder.svg"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Research in project `p` with one experiment and its child: runs 1, 2 (failed) and 3
/// ran the first, run 4 runs the child.
async fn research(pool: &PgPool, p: Uuid, owner: &Person) {
    let research = Uuid::new_v4();
    sqlx::query("INSERT INTO research(id,project_id,owner_id,goal,metric,direction,run_command) VALUES($1,$2,$3,'Faster decode','tokens_per_s','max','python bench.py')")
        .bind(research).bind(p).bind(owner.who.id).execute(pool).await.unwrap();
    let (base, child) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO experiments(id,research_id,title,branch,frozen) VALUES($1,$2,'Baseline','research/baseline',TRUE)")
        .bind(base).bind(research).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO experiments(id,research_id,parent_id,title,branch) VALUES($1,$2,$3,'Batch 48','research/batch-48')")
        .bind(child).bind(research).bind(base).execute(pool).await.unwrap();
    for (number, experiment, status, metric, metrics) in [
        (
            1,
            base,
            "completed",
            Some(4920.4),
            json!({"p50_ms": 12.1, "hit_rate": 0.931}),
        ),
        (2, base, "failed", None, json!({})),
        (3, base, "completed", Some(5012.0), json!({})),
        (4, child, "running", None, json!({})),
    ] {
        sqlx::query("INSERT INTO research_runs(id,research_id,experiment_id,number,commit_sha,status,metric,metrics) VALUES($1,$2,$3,$4,'3f2a9c1d0e4b',$5,$6,$7)")
            .bind(Uuid::new_v4()).bind(research).bind(experiment).bind(number).bind(status).bind(metric).bind(metrics)
            .execute(pool).await.unwrap();
    }
}

const TABLE: &str = "\\begin{tabular}{lrr}
  Decode & 4{,}920 & 12.1 \\\\ % run 1: tokens_per_s; run 1: P50_MS
\\end{tabular}
Throughput rose to 4,950 tokens/s. % run 1
Hits were 93.1\\%. % Run #1 : hit_rate
We saw 12 ms. % run 9: p50_ms
The tail was 30 ms. % run 1: p99_ms
About 5,000. % run 2
Still going at 7. % run 4
";

#[sqlx::test(migrations = "./migrations")]
async fn numbers_are_checked_against_runs_over_each_persons_drafts(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let ben = person(&pool, "Ben").await;
    let out = person(&pool, "Out").await;
    let p = project(&pool, &ana, &[&ben]).await;
    let app = app(&pool).await;
    let beamer = deck(&pool, &ana, p, "beamer").await;
    let route = format!("/api/projects/{p}/papers/{}/numbers", beamer.id);

    let (status, answer) = call(&app, &ben, "GET", &route, json!(null)).await;
    assert_eq!(
        (status, answer),
        (StatusCode::OK, json!({"available": false}))
    );
    let (status, _) = call(&app, &out, "GET", &route, json!(null)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    research(&pool, p, &ana).await;
    let (_, answer) = call(&app, &ana, "GET", &route, json!(null)).await;
    assert_eq!(answer["available"], true);
    assert_eq!(answer["metric"], "tokens_per_s");
    assert_eq!(answer["counts"]["total"], 0);
    let runs: Vec<i64> = answer["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["number"].as_i64().unwrap())
        .collect();
    assert_eq!(runs, [4, 3, 2, 1]);

    // Ana's draft holds the markers; Ben, who has no draft, sees main's none.
    let base = main_of(&pool, p).await;
    let path = beamer.main_path();
    let text = git(&pool, p, &["show", &format!("main:{path}")]).await;
    let drafted = format!("{text}{TABLE}");
    paper::keep_draft(&pool, &beamer, ana.who.id, &path, &base, &drafted)
        .await
        .unwrap();
    let (_, theirs) = call(&app, &ben, "GET", &route, json!(null)).await;
    assert_eq!(theirs["counts"]["total"], 0);
    let (_, answer) = call(&app, &ana, "GET", &route, json!(null)).await;
    assert_eq!(
        answer["counts"],
        json!({"total": 8, "matches": 3, "differs": 1, "noRun": 1, "noValue": 1, "unfinished": 2, "newer": 3})
    );
    let first = text.lines().count() + 2;
    let items = answer["items"].as_array().unwrap();
    let at = |line: usize| -> Vec<&Value> {
        items
            .iter()
            .filter(|i| i["line"] == line && i["path"] == path.as_str())
            .collect()
    };
    let row = at(first);
    assert_eq!(row.len(), 2);
    assert_eq!(
        (
            &row[0]["outcome"],
            &row[0]["printed"],
            &row[0]["newer"]["run"],
            &row[0]["newer"]["printed"]
        ),
        (
            &json!("matches"),
            &json!("4920.4"),
            &json!(3),
            &json!("5012")
        )
    );
    assert_eq!(row[0]["newer"]["fix"]["label"], "Use run 3");
    assert_eq!(
        (&row[1]["outcome"], &row[1]["name"], &row[1]["newer"]),
        (&json!("matches"), &json!("p50_ms"), &Value::Null)
    );
    let differs = &at(first + 2)[0];
    assert_eq!(differs["outcome"], "differs");
    assert_eq!(differs["number"]["written"], "4,950");
    assert_eq!(differs["fix"]["label"], "Use 4,920");
    let fixed = &differs["fix"]["edits"][0];
    let line = differs["lineText"].as_str().unwrap();
    let mut chars: Vec<u16> = line.encode_utf16().collect();
    chars.splice(
        fixed["from"].as_u64().unwrap() as usize..fixed["to"].as_u64().unwrap() as usize,
        fixed["text"].as_str().unwrap().encode_utf16(),
    );
    assert_eq!(
        String::from_utf16(&chars).unwrap(),
        "Throughput rose to 4,920 tokens/s. % run 1"
    );
    assert_eq!(at(first + 3)[0]["outcome"], "matches", "93.1\\% is 0.931");
    assert_eq!(at(first + 4)[0]["outcome"], "no-run");
    assert_eq!(at(first + 5)[0]["outcome"], "no-value");
    assert_eq!(
        (&at(first + 6)[0]["outcome"], &at(first + 6)[0]["status"]),
        (&json!("unfinished"), &json!("failed"))
    );
    // Run 2 failed; run 3 ran its experiment again and finished.
    assert_eq!(at(first + 6)[0]["newer"]["fix"]["label"], "Use run 3");
    assert_eq!(
        (&at(first + 7)[0]["outcome"], &at(first + 7)[0]["status"]),
        (&json!("unfinished"), &json!("running"))
    );

    // Once saved, everyone who may see the project sees the same markers.
    paper::save_drafts(&pool, &ana.who, &beamer, SaveInput::default())
        .await
        .unwrap();
    let (_, theirs) = call(&app, &ben, "GET", &route, json!(null)).await;
    assert_eq!(theirs["counts"]["total"], 8);

    // A Marp deck's markers are Markdown comments, kept out of its slides by Marp.
    let marp = deck(&pool, &ana, p, "marp").await;
    let base = main_of(&pool, p).await;
    let path = marp.main_path();
    let text = git(&pool, p, &["show", &format!("main:{path}")]).await;
    let drafted = format!("{text}\nDecode ran at **4,920** tokens/s. <!-- run 1 -->\n\n```\n4,000 <!-- run 1 -->\n```\n");
    paper::keep_draft(&pool, &marp, ana.who.id, &path, &base, &drafted)
        .await
        .unwrap();
    let route = format!("/api/projects/{p}/papers/{}/numbers", marp.id);
    let (_, answer) = call(&app, &ana, "GET", &route, json!(null)).await;
    assert_eq!(answer["counts"]["total"], 1, "code blocks are left alone");
    assert_eq!(answer["items"][0]["outcome"], "matches");
    assert_eq!(answer["items"][0]["newer"]["run"], 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_project_chat_is_told_about_its_papers_and_slides(pool: PgPool) {
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    assert_eq!(paper::prompt(&pool, p, true, true).await, None);
    paper::create(
        &pool,
        &ana.who,
        p,
        from_template("Decode throughput", "article"),
    )
    .await
    .unwrap();
    deck(&pool, &ana, p, "marp").await;
    let text = paper::prompt(&pool, p, true, false).await.unwrap();
    assert!(text.contains("- “Decode throughput”: a LaTeX paper, paper/main.tex"));
    assert!(text.contains("- “Decode throughput”: Marp slides (Markdown), slides/slides.md"));
    // A model that calls tools changes them with the paper tools, workspace or not.
    assert!(text.contains("change one with paper_edit"));
    assert!(!text.contains("workspace"));
    let with_workspace = paper::prompt(&pool, p, true, true).await.unwrap();
    assert!(with_workspace.contains("change one with paper_edit"));
    assert!(with_workspace.contains("not in the workspace"));
    // One that cannot is told what is left to it.
    let plain = paper::prompt(&pool, p, false, false).await.unwrap();
    assert!(plain.contains("no workspace, so you cannot change their files"));
    assert!(!plain.contains("paper_edit"));
    let plain = paper::prompt(&pool, p, false, true).await.unwrap();
    assert!(plain.contains("edit its files in this workspace"));
    assert!(!text.contains("marker"), "no research, no markers");
    research(&pool, p, &ana).await;
    let text = paper::prompt(&pool, p, true, true).await.unwrap();
    assert!(text.contains(
        "`% run 3: tokens_per_s` in LaTeX or `<!-- run 3: tokens_per_s -->` in Markdown"
    ));
}

/// The build script run on this machine as a workspace pod would run it, with a real
/// Tectonic, as in tests/paper.rs: set OBLETH_CHAT_TEST_TECTONIC to the folder that
/// holds the binary, and OBLETH_CHAT_TEST_TECTONIC_CACHE to keep its packages.
struct LocalPod {
    root: tempfile::TempDir,
    bin: String,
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
        let cache = std::env::var("OBLETH_CHAT_TEST_TECTONIC_CACHE")
            .unwrap_or_else(|_| format!("{root}/.cache/tectonic"));
        let script = script
            .replace("PATH=/usr/local/bin:", &format!("PATH={}:", self.bin))
            .replace(build::CACHE, &cache)
            .replace("/workspace/", &format!("{root}/"));
        let dir = format!("{root}/.obleth-papers/paper");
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

#[sqlx::test(migrations = "./migrations")]
async fn the_beamer_deck_builds_with_tectonic(pool: PgPool) {
    let Ok(bin) = std::env::var("OBLETH_CHAT_TEST_TECTONIC") else {
        eprintln!("Skipping: set OBLETH_CHAT_TEST_TECTONIC to the folder holding tectonic");
        return;
    };
    let ana = person(&pool, "Ana").await;
    let p = project(&pool, &ana, &[]).await;
    let pod = LocalPod {
        root: tempfile::tempdir().unwrap(),
        bin,
    };
    let beamer = deck(&pool, &ana, p, "beamer").await;
    let outcome = build::execute(&pool, &beamer, ana.who.id, PaperBuild::Tectonic, &pod).await;
    assert!(outcome.ok, "{:?} {}", outcome.error, outcome.log_tail);
    assert_eq!(outcome.pages, Some(3), "a title slide and two more");
    assert!(outcome.pdf.unwrap().starts_with(b"%PDF-"));
    assert_eq!(outcome.problems, json!([]));
}
