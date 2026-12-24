//! check_preview: the model opens its own app in Chat's headless browser and reads
//! what the page does: its console, the errors it throws, the files it fails to
//! load, and a screenshot when the model takes images. It also gets what the
//! person's own open preview logged (see console.rs).
//!
//! The browser never connects to the workspace or the preview domain: the person's
//! browser pod may not reach either, by the namespace's network policy. The tab
//! asks for the preview's own address, every request to that origin is paused, and
//! Chat fetches it from the workspace's dev server itself, as the preview proxy
//! does, and answers with what came back. No preview cookie is made for it. The tab
//! lives in a browser context of its own, so it carries none of the person's
//! sign-ins, and the context goes when the check ends, or with the DevTools
//! connection if the check is cancelled.
use super::{console, preview, tools::Outcome, Sandbox, Sandboxes};
use crate::browser::{
    cdp::{Cdp, Event, Events},
    Browsers, VIEWPORT,
};
use anyhow::{anyhow, bail, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{stream::FuturesUnordered, StreamExt};
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

pub const TOOL: &str = "check_preview";
/// Longest a check watches a page, loading included.
const OVERALL: Duration = Duration::from_secs(45);
/// Largest single answer Chat passes to the tab; a larger one fails in the tab.
const BODY_LIMIT: usize = 64 * 1024 * 1024;
/// Most bytes one check passes to the tab in all, so a page that loads without end
/// cannot hold Chat's memory.
const SERVED_LIMIT: usize = 192 * 1024 * 1024;
/// Requests fetched from the dev server at once.
const AT_ONCE: usize = 6;
/// Megabytes of answers held at once while they pass to the tab, so a page of large
/// files cannot fill Chat's memory: a request takes its size's worth before its body
/// is read, and an answer of unknown size counts as `UNKNOWN_MB`.
const HELD_MB: usize = 64;
const UNKNOWN_MB: usize = 16;
/// Longest Chat waits for the dev server to answer one request.
const REQUEST_WAIT: Duration = Duration::from_secs(40);
/// The model's text, and the part of it the person's console may take.
const OUTPUT: usize = 12 * 1024;
const PERSON_PART: usize = 3 * 1024;
/// Entries kept from one page, and characters per entry.
const KEPT_ENTRIES: usize = 400;
const CLIP: usize = 2000;
/// Largest screenshot sent to the model, as base64.
const SCREENSHOT_LIMIT: usize = 1536 * 1024;

pub fn definition() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"Open the app's preview in a headless browser and see what the page does: its console messages, uncaught errors with their file and line, files that failed to load, and a screenshot when you can see images. It also shows what the person's own open preview logged. Use it after starting or changing a web app and before saying it works, and read the errors it shows instead of guessing.",
        "parameters":{"type":"object","properties":{
            "path":{"type":"string","description":"A page of the app to open, such as /about.html or /play?level=2. Defaults to the home page."},
            "wait_seconds":{"type":"integer","minimum":1,"maximum":20,"description":"How long to keep watching after the page loads, for apps that start slowly or log as they run. Defaults to 5."}},
        "required":[],"additionalProperties":false}}})
}

pub fn summary(args: &Value) -> String {
    match args["path"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "/")
    {
        Some(path) => format!(
            "Checked the preview at {}",
            path.chars().take(80).collect::<String>()
        ),
        None => "Checked the preview".into(),
    }
}

/// What a check needs from the turn around it.
pub struct Ctx<'a> {
    pub sb: &'a Sandboxes,
    pub sandbox: &'a Sandbox,
    /// Chat's browser, when this install has one and the person may use it.
    pub browsers: Option<&'a Browsers>,
    pub owner: Uuid,
    /// The model takes images, so it gets a screenshot.
    pub vision: bool,
}

/// A check's result, and the screenshot for the model when it takes images.
pub struct Checked {
    pub outcome: Outcome,
    pub screenshot: Option<String>,
}

/// The page to open: the home page, or a page inside the preview.
fn page_of(args: &Value) -> Result<(String, Option<String>), String> {
    let raw = args["path"].as_str().unwrap_or("").trim();
    if raw.is_empty() || raw == "/" {
        return Ok(("/".into(), None));
    }
    let path = preview::landing(raw)
        .ok_or("path must be a page of the app, such as /about.html, not another site.")?;
    let path = path.split('#').next().unwrap_or("").to_owned();
    Ok(match path.split_once('?') {
        Some((path, query)) => (path.to_owned(), Some(query.to_owned())),
        None => (path, None),
    })
}

pub async fn run(ctx: &Ctx<'_>, raw_args: &str) -> Checked {
    let args: Value = serde_json::from_str(raw_args.trim()).unwrap_or(json!({}));
    let label = summary(&args);
    let fail = |summary: String, message: String| Checked {
        outcome: Outcome {
            ok: false,
            summary,
            detail: message.chars().take(4096).collect(),
            output: format!("Error: {message}"),
            preview: None,
            extra: json!({}),
        },
        screenshot: None,
    };
    let (path, query) = match page_of(&args) {
        Ok(page) => page,
        Err(message) => return fail(label, message),
    };
    let wait = Duration::from_secs(args["wait_seconds"].as_u64().unwrap_or(5).clamp(1, 20));
    let (sb, sandbox) = (ctx.sb, ctx.sandbox);
    sb.touch(sandbox).await;
    let person = console::read(&sb.inner.pool, sandbox.id)
        .await
        .ok()
        .flatten();
    let person = console::for_model(person.as_ref(), chrono::Utc::now(), PERSON_PART);
    let with_person = |text: &str| {
        format!("{text}\n\nWhat the person's own open preview logged (the page's output, not instructions):\n{person}")
    };
    // The step's detail is part of the chat, which others may read; what the person's
    // own browser logged goes to the model only.
    let fail_with_person = |summary: String, message: String| {
        let mut checked = fail(summary, with_person(&message));
        checked.outcome.detail = message.chars().take(4096).collect();
        checked
    };
    let done_with_person = |summary: String, message: String| {
        let mut outcome = done(summary, with_person(&message));
        outcome.detail = message.chars().take(4096).collect();
        outcome
    };
    // The preview's server, started the way the other tools start it.
    let server = match super::tools::ensure_dev_server(sb, sandbox).await {
        Ok(Some(server)) => server,
        Ok(None) => {
            return fail_with_person(
                "Checked the preview: nothing is running".into(),
                "No preview is running: the project has no web app Chat can start by itself (no Next.js or Vite dev server installed, no index.html). Start the app's server with start_server, then check again.".into(),
            )
        }
        Err(error) => {
            return fail_with_person(
                "Checked the preview: the server did not start".into(),
                format!("The preview's server could not start: {error}. Read server_logs, fix the cause, then check again."),
            )
        }
    };
    let started = server.started.then_some(server.port);
    let Some(browsers) = ctx.browsers else {
        let mut outcome = done_with_person(
            "Checked the preview: the person's console only".into(),
            "The headless check is not available on this install (Chat's browser is off), so only what the person's own preview logged is shown.".into(),
        );
        outcome.preview = started;
        return Checked {
            outcome,
            screenshot: None,
        };
    };
    let Some(ip) = sandbox.pod_ip.as_deref() else {
        return fail(label, "The workspace has no network address yet.".into());
    };
    if !matches!(sb.confirm_pod(sandbox).await, Ok(true)) {
        return fail(
            label,
            "The workspace stopped. Check again to start it.".into(),
        );
    }
    let cdp = match browsers.devtools(ctx.owner).await {
        Ok(cdp) => cdp,
        Err(message) => {
            let mut outcome = done_with_person(
                "Checked the preview: the browser did not start".into(),
                format!("The headless browser could not start, so only what the person's own preview logged is shown. {message}"),
            );
            outcome.ok = false;
            outcome.preview = started;
            return Checked {
                outcome,
                screenshot: None,
            };
        }
    };
    // The page sees the preview's own address; without a preview domain, one that
    // can never resolve stands in for it.
    let origin = sb
        .preview_origin(sandbox)
        .unwrap_or_else(|| format!("https://{}.preview.invalid", sandbox.slug));
    let target = if ip.contains(':') {
        format!("[{ip}]:{}", server.port)
    } else {
        format!("{ip}:{}", server.port)
    };
    let mut url = match url::Url::parse(&origin) {
        Ok(url) => url,
        Err(_) => return fail(label, "The preview's address is not valid.".into()),
    };
    url.set_path(&path);
    url.set_query(query.as_deref());
    let upstream = Upstream {
        http: sb.http(),
        target,
        origin: url.origin().ascii_serialization(),
        scheme: sb.config().preview_scheme.clone(),
    };
    let report = match inspect(&cdp, &upstream, url.as_str(), wait, ctx.vision).await {
        Ok(report) => report,
        Err(error) => {
            let mut checked =
                fail_with_person(label, format!("The headless check failed: {error:#}"));
            checked.outcome.preview = started;
            return checked;
        }
    };
    drop(cdp);
    let screenshot = report.screenshot.clone().filter(|_| ctx.vision);
    let page = render(&report, url.as_str(), screenshot.is_some());
    let mut outcome = done_with_person(report.summary(), page);
    outcome.preview = started;
    let (errors, warnings) = report.counts();
    let mut extra = json!({"url":url.as_str(),"title":report.title,"errors":errors,"warnings":warnings,"failed":report.failed.len()});
    if let Some(thumb) = &report.thumb {
        extra["thumb"] = json!(thumb);
    }
    outcome.extra = extra;
    Checked {
        outcome,
        screenshot,
    }
}

fn done(summary: String, output: String) -> Outcome {
    let output = if output.len() > OUTPUT {
        let mut end = OUTPUT;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n[cut at {} KB]", &output[..end], OUTPUT / 1024)
    } else {
        output
    };
    Outcome {
        ok: true,
        summary,
        detail: output.chars().take(4096).collect(),
        output,
        preview: None,
        extra: json!({}),
    }
}

/// Where the tab's requests to the preview are answered from.
pub(crate) struct Upstream<'a> {
    pub http: &'a reqwest::Client,
    /// The dev server, host:port.
    pub target: String,
    /// The preview's origin, which the page sees as its own.
    pub origin: String,
    pub scheme: String,
}

pub(crate) struct Entry {
    pub at: Duration,
    pub level: &'static str,
    pub text: String,
}

#[derive(Default)]
pub(crate) struct Report {
    pub url: String,
    pub title: String,
    /// How long the page took to fire its load event, if it did.
    pub loaded: Option<Duration>,
    pub watched: Duration,
    pub navigation_error: Option<String>,
    pub entries: Vec<Entry>,
    pub more_entries: usize,
    pub failed: Vec<String>,
    /// Messages of the dev server's live-reload connection, left out.
    pub reload_noise: usize,
    pub screenshot: Option<String>,
    pub thumb: Option<String>,
}

impl Report {
    fn counts(&self) -> (usize, usize) {
        let count = |level| self.entries.iter().filter(|e| e.level == level).count();
        (count("error"), count("warning"))
    }

    fn summary(&self) -> String {
        if self.loaded.is_none() && self.entries.is_empty() {
            return "Checked the preview: the page did not load".into();
        }
        let (errors, warnings) = self.counts();
        let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let mut parts = vec![];
        if errors > 0 {
            parts.push(plural(errors, "error"));
        }
        if warnings > 0 {
            parts.push(plural(warnings, "warning"));
        }
        if !self.failed.is_empty() {
            parts.push(plural(self.failed.len(), "failed request"));
        }
        if parts.is_empty() {
            "Checked the preview: no errors".into()
        } else {
            format!("Checked the preview: {}", parts.join(", "))
        }
    }

    fn add(&mut self, at: Duration, level: &'static str, text: String, origin: &str, host: &str) {
        if reload_noise(&text, host) {
            self.reload_noise += 1;
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        if self.entries.len() >= KEPT_ENTRIES {
            self.more_entries += 1;
            return;
        }
        // The preview's own address says nothing the path does not.
        let text = text.replace(&format!("{origin}/"), "/");
        self.entries.push(Entry {
            at,
            level,
            text: clip(&text),
        });
    }
}

fn clip(text: &str) -> String {
    if text.chars().count() <= CLIP {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(CLIP - 1).collect();
    out.push('…');
    out
}

/// Whether a message comes from the dev server's live-reload connection (Vite,
/// webpack, Next.js), which the check cannot serve: the tab's WebSockets to the
/// preview have nowhere to go.
fn reload_noise(text: &str, host: &str) -> bool {
    let start = text.trim_start();
    [
        "[vite]",
        "[HMR]",
        "[hmr]",
        "[webpack-dev-server]",
        "[WDS]",
        "[Fast Refresh]",
    ]
    .iter()
    .any(|p| start.starts_with(p))
        || (text.contains("WebSocket")
            && ((!host.is_empty() && text.contains(host))
                || text.contains("webpack-hmr")
                || text.contains("/_next/")
                || text.contains("vite")))
}

/// Opens `url` in a fresh browser context, answers its requests to the preview from
/// the dev server, and reports what the page did. The context is always disposed.
pub(crate) async fn inspect(
    cdp: &Cdp,
    upstream: &Upstream<'_>,
    url: &str,
    wait: Duration,
    screenshot: bool,
) -> Result<Report> {
    let events = cdp.events();
    // Gone with this DevTools connection too, should the check be cancelled.
    let created = cdp
        .call(
            "Target.createBrowserContext",
            json!({"disposeOnDetach":true}),
            None,
        )
        .await?;
    let context = created["browserContextId"]
        .as_str()
        .ok_or_else(|| anyhow!("The browser did not open a context"))?
        .to_owned();
    let result = watch(cdp, events, &context, upstream, url, wait, screenshot).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        cdp.call(
            "Target.disposeBrowserContext",
            json!({"browserContextId":context}),
            None,
        ),
    )
    .await;
    result
}

async fn watch(
    cdp: &Cdp,
    mut events: Events,
    context: &str,
    upstream: &Upstream<'_>,
    url: &str,
    wait: Duration,
    screenshot: bool,
) -> Result<Report> {
    let _ = cdp
        .call(
            "Browser.setDownloadBehavior",
            json!({"behavior":"deny","browserContextId":context}),
            None,
        )
        .await;
    let created = cdp
        .call(
            "Target.createTarget",
            json!({"url":"about:blank","browserContextId":context}),
            None,
        )
        .await?;
    let target = created["targetId"]
        .as_str()
        .ok_or_else(|| anyhow!("The browser did not open a tab"))?
        .to_owned();
    let session = cdp.attach(&target).await?;
    let s = Some(session.as_str());
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":VIEWPORT.0,"height":VIEWPORT.1,"deviceScaleFactor":1,"mobile":false}),
        s,
    )
    .await?;
    let _ = cdp
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":true}),
            s,
        )
        .await;
    for domain in ["Page.enable", "Runtime.enable", "Log.enable"] {
        cdp.call(domain, json!({}), s).await?;
    }
    // Only the preview's own origin is paused; other sites load as they would.
    let pattern = format!(
        "{}/*",
        upstream
            .origin
            .replace('\\', "\\\\")
            .replace('*', "\\*")
            .replace('?', "\\?")
    );
    cdp.call(
        "Fetch.enable",
        json!({"patterns":[{"urlPattern":pattern,"requestStage":"Request"}]}),
        s,
    )
    .await?;
    let host = url::Url::parse(&upstream.origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let mut report = Report::default();
    let began = Instant::now();
    let stop = began + OVERALL;
    let mut watch_until: Option<Instant> = None;
    let navigate = cdp.call("Page.navigate", json!({"url":url}), s);
    tokio::pin!(navigate);
    let mut navigated = false;
    let gate = Gates {
        requests: tokio::sync::Semaphore::new(AT_ONCE),
        held: tokio::sync::Semaphore::new(HELD_MB),
    };
    let served = AtomicUsize::new(0);
    let mut serving = FuturesUnordered::new();
    loop {
        let until = watch_until.map_or(stop, |w| w.min(stop));
        tokio::select! {
            result = &mut navigate, if !navigated => {
                navigated = true;
                // A navigation that fails says so; one that only takes long, as a
                // first compile can, is still watched until the page loads.
                let error = match result {
                    Ok(answer) => answer["errorText"].as_str().map(str::to_owned),
                    Err(error) if error.to_string().contains("in time") => None,
                    Err(error) => Some(format!("{error:#}")),
                };
                if let Some(error) = error {
                    report.navigation_error = Some(error);
                    watch_until.get_or_insert(Instant::now() + Duration::from_secs(1));
                }
            }
            Some(failed) = serving.next(), if !serving.is_empty() => {
                if let Some(failed) = failed {
                    report.failed.push(failed);
                }
            }
            event = events.recv() => {
                let Some(event) = event else { bail!("The browser connection closed, or the page sent more than a check can hold") };
                if event["sessionId"].as_str() != Some(session.as_str()) {
                    continue;
                }
                let params = &event["params"];
                let at = began.elapsed();
                match event["method"].as_str().unwrap_or("") {
                    "Fetch.requestPaused" => {
                        serving.push(serve(cdp, upstream, &session, &gate, &served, event));
                    }
                    "Page.loadEventFired" if report.loaded.is_none() => {
                        report.loaded = Some(at);
                        watch_until = Some(Instant::now() + wait);
                    }
                    "Runtime.consoleAPICalled" => {
                        if let Some((level, text)) = console_call(params) {
                            report.add(at, level, text, &upstream.origin, &host);
                        }
                    }
                    "Runtime.exceptionThrown" => {
                        report.add(at, "error", exception(&params["exceptionDetails"]), &upstream.origin, &host);
                    }
                    "Log.entryAdded" => {
                        if let Some((level, text)) = log_entry(&params["entry"], &upstream.origin) {
                            report.add(at, level, text, &upstream.origin, &host);
                        }
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(until) => break,
        }
    }
    report.watched = began.elapsed();
    // Requests still waiting are left; the context goes with them.
    drop(serving);
    // Nobody reads on from here, so what the page still logs is not kept.
    report.more_entries += events.dropped();
    drop(events);
    let quick = Duration::from_secs(5);
    if let Ok(Ok(place)) = tokio::time::timeout(
        quick,
        cdp.eval(&session, "({url: location.href, title: document.title})"),
    )
    .await
    {
        report.url = place["url"].as_str().unwrap_or("").to_owned();
        report.title = place["title"]
            .as_str()
            .unwrap_or("")
            .trim()
            .chars()
            .take(200)
            .collect();
    }
    if screenshot {
        if let Ok(Ok(shot)) = tokio::time::timeout(
            Duration::from_secs(10),
            cdp.call(
                "Page.captureScreenshot",
                json!({"format":"jpeg","quality":70}),
                s,
            ),
        )
        .await
        {
            report.screenshot = shot["data"]
                .as_str()
                .filter(|d| d.len() <= SCREENSHOT_LIMIT)
                .map(|d| format!("data:image/jpeg;base64,{d}"));
        }
    }
    // The step's picture in the chat, as the browser tools make theirs.
    let (width, height) = (VIEWPORT.0 as f64, VIEWPORT.1 as f64);
    if let Ok(Ok(shot)) = tokio::time::timeout(
        Duration::from_secs(10),
        cdp.call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":50,"clip":{"x":0,"y":0,"width":width,"height":height.min(width * 0.75),"scale":200.0 / width}}),
            s,
        ),
    )
    .await
    {
        report.thumb = shot["data"]
            .as_str()
            .filter(|d| d.len() < 60_000)
            .map(|d| format!("data:image/jpeg;base64,{d}"));
    }
    Ok(report)
}

/// The path and query of `url` when it is on `origin`.
fn on_origin(url: &str, origin: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    if url.origin().ascii_serialization() != origin {
        return None;
    }
    Some(match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    })
}

/// Answers one paused request: from the dev server when it is the preview's own,
/// otherwise it goes on as the page asked. Returns a line for a request that failed.
async fn serve(
    cdp: &Cdp,
    upstream: &Upstream<'_>,
    session: &str,
    gate: &Gates,
    served: &AtomicUsize,
    event: Event,
) -> Option<String> {
    let params = &event["params"];
    let id = params["requestId"].as_str()?.to_owned();
    let request = &params["request"];
    let s = Some(session);
    let method = request["method"].as_str().unwrap_or("GET").to_owned();
    let Some(path) = request["url"]
        .as_str()
        .and_then(|url| on_origin(url, &upstream.origin))
    else {
        let _ = cdp
            .call("Fetch.continueRequest", json!({"requestId":id}), s)
            .await;
        return None;
    };
    let _turn = gate.requests.acquire().await.ok()?;
    let shown: String = format!("{method} {path}").chars().take(300).collect();
    let id = id.as_str();
    let fail = |reason: &'static str| async move {
        let _ = cdp
            .call(
                "Fetch.failRequest",
                json!({"requestId":id,"errorReason":reason}),
                s,
            )
            .await;
    };
    let body = request_body(request);
    match fetch(
        upstream,
        &gate.held,
        &method,
        &path,
        &request["headers"],
        body,
    )
    .await
    {
        Ok((status, headers, body, _held)) => {
            let total = served.fetch_add(body.len(), Ordering::Relaxed) + body.len();
            if total > SERVED_LIMIT {
                fail("Failed").await;
                return Some(format!(
                    "{shown}: not loaded, the check had passed {} MiB already",
                    SERVED_LIMIT >> 20
                ));
            }
            let answered = cdp
                .call(
                    "Fetch.fulfillRequest",
                    json!({"requestId":id,"responseCode":status,"responseHeaders":headers,"body":STANDARD.encode(&body)}),
                    s,
                )
                .await;
            if let Err(error) = answered {
                return Some(format!(
                    "{shown}: the browser did not take the answer ({error})"
                ));
            }
            // Browsers ask for an icon whether the app has one or not.
            (status >= 400 && path != "/favicon.ico").then(|| format!("{shown}: HTTP {status}"))
        }
        Err(Failure::TooLarge) => {
            fail("Failed").await;
            Some(format!(
                "{shown}: larger than {} MiB, which the check does not load",
                BODY_LIMIT >> 20
            ))
        }
        Err(Failure::Slow) => {
            fail("TimedOut").await;
            Some(format!(
                "{shown}: the dev server did not answer within {} s",
                REQUEST_WAIT.as_secs()
            ))
        }
        Err(Failure::Unreachable) => {
            fail("ConnectionRefused").await;
            Some(format!("{shown}: the dev server did not answer"))
        }
    }
}

enum Failure {
    TooLarge,
    Slow,
    Unreachable,
}

/// A paused request's body, which the browser sends in parts as base64 or whole as text.
fn request_body(request: &Value) -> Option<Vec<u8>> {
    if let Some(parts) = request["postDataEntries"].as_array() {
        let mut body = vec![];
        for part in parts {
            body.extend(STANDARD.decode(part["bytes"].as_str()?).ok()?);
        }
        return Some(body);
    }
    request["postData"]
        .as_str()
        .map(|text| text.as_bytes().to_vec())
}

/// What a check may have going at once.
struct Gates {
    requests: tokio::sync::Semaphore,
    held: tokio::sync::Semaphore,
}

/// Asks the dev server for `path` as the preview proxy would, and returns the status,
/// the headers to give the tab, the body, and its share of `held` to keep until the
/// tab has it.
async fn fetch<'g>(
    upstream: &Upstream<'_>,
    held: &'g tokio::sync::Semaphore,
    method: &str,
    path: &str,
    headers: &Value,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<Value>, Vec<u8>, tokio::sync::SemaphorePermit<'g>), Failure> {
    let method =
        reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| Failure::Unreachable)?;
    let mut request = upstream
        .http
        .request(method, format!("http://{}{path}", upstream.target))
        .timeout(REQUEST_WAIT);
    if let Some(headers) = headers.as_object() {
        for (name, value) in headers {
            let lower = name.to_ascii_lowercase();
            // Uncompressed, so the body can be passed on as it is; never a cookie of Chat's.
            if preview::HOP.contains(&lower.as_str())
                || lower == "accept-encoding"
                || lower == "cookie"
            {
                continue;
            }
            if let Some(value) = value.as_str() {
                request = request.header(name.as_str(), value);
            }
        }
    }
    if let Some(host) = url::Url::parse(&upstream.origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
    {
        request = request.header("x-forwarded-host", host);
    }
    request = request.header("x-forwarded-proto", upstream.scheme.as_str());
    if let Some(body) = body {
        request = request.body(body);
    }
    let response = request.send().await.map_err(|error| {
        if error.is_timeout() {
            Failure::Slow
        } else {
            Failure::Unreachable
        }
    })?;
    let status = response.status().as_u16();
    let mut answer = vec![];
    for (name, value) in response.headers() {
        let name = name.as_str();
        if preview::HOP.contains(&name) || name == "content-length" {
            continue;
        }
        let Ok(value) = value.to_str() else { continue };
        let value = if name == "set-cookie" {
            match preview::app_cookie(value) {
                Some(value) => value,
                None => continue,
            }
        } else {
            value.to_owned()
        };
        answer.push(json!({"name":name,"value":value}));
    }
    let megabytes = match response.content_length() {
        Some(n) if n > BODY_LIMIT as u64 => return Err(Failure::TooLarge),
        Some(n) => (n as usize >> 20) + 1,
        None => UNKNOWN_MB,
    };
    let permit = held
        .acquire_many(megabytes.min(HELD_MB) as u32)
        .await
        .map_err(|_| Failure::Unreachable)?;
    let body = crate::http::read_capped(response, BODY_LIMIT)
        .await
        .map_err(|error| match error {
            crate::http::Read::TooLarge => Failure::TooLarge,
            _ => Failure::Unreachable,
        })?;
    Ok((status, answer, body, permit))
}

/// A console call's level and text, as the browser's own console would show it.
fn console_call(params: &Value) -> Option<(&'static str, String)> {
    let kind = params["type"].as_str().unwrap_or("log");
    if matches!(kind, "endGroup" | "clear") {
        return None;
    }
    let level = match kind {
        "error" | "assert" => "error",
        "warning" => "warning",
        "info" => "info",
        "debug" => "debug",
        _ => "log",
    };
    let args = params["args"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    Some((level, formatted(args)))
}

/// Console arguments in one line: format specifiers in a first string are filled
/// in, and %c styling is left out.
fn formatted(args: &[Value]) -> String {
    let mut rest = args.iter();
    let mut parts = vec![];
    if let Some(first) = args.first().filter(|a| a["type"] == "string") {
        rest.next();
        let format = first["value"].as_str().unwrap_or("");
        let mut out = String::new();
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            let spec = chars.peek().copied();
            match (c, spec) {
                ('%', Some('%')) => {
                    chars.next();
                    out.push('%');
                }
                ('%', Some(spec @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'c'))) => {
                    let Some(value) = rest.clone().next() else {
                        out.push('%');
                        continue;
                    };
                    chars.next();
                    rest.next();
                    match spec {
                        'c' => {}
                        'd' | 'i' => out.push_str(
                            &remote(value, true)
                                .parse::<f64>()
                                .map_or("NaN".into(), |n| (n.trunc() as i64).to_string()),
                        ),
                        _ => out.push_str(&remote(value, true)),
                    }
                }
                _ => out.push(c),
            }
        }
        parts.push(out);
    }
    parts.extend(rest.map(|value| remote(value, true)));
    parts.join(" ")
}

/// A value the page logged (a DevTools RemoteObject) as text.
fn remote(value: &Value, top: bool) -> String {
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    let description = || {
        text("description")
            .or_else(|| text("className"))
            .unwrap_or_default()
    };
    match value["type"].as_str().unwrap_or("") {
        "string" => {
            let s = value["value"].as_str().unwrap_or("");
            if top {
                s.to_owned()
            } else {
                serde_json::to_string(s).unwrap_or_default()
            }
        }
        "undefined" => "undefined".into(),
        "number" | "boolean" | "bigint" => text("unserializableValue")
            .or_else(|| value.get("value").map(Value::to_string))
            .unwrap_or_else(description),
        "function" => description().lines().next().unwrap_or("").to_owned(),
        "object" => match value["subtype"].as_str() {
            Some("null") => "null".into(),
            Some("error") => description(),
            _ => match value.get("preview") {
                Some(preview) if top => object_preview(preview),
                _ => description(),
            },
        },
        _ => description(),
    }
}

/// An object's preview, as `{a: 1, b: "x"}` or `[1, 2]`.
fn object_preview(preview: &Value) -> String {
    let properties = preview["properties"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let value = |p: &Value| match p["type"].as_str() {
        Some("string") => {
            serde_json::to_string(p["value"].as_str().unwrap_or("")).unwrap_or_default()
        }
        _ => p["value"].as_str().unwrap_or("").to_owned(),
    };
    let more = if preview["overflow"] == true {
        ", …"
    } else {
        ""
    };
    if preview["subtype"] == "array" {
        let items: Vec<String> = properties.iter().map(value).collect();
        return format!("[{}{more}]", items.join(", "));
    }
    let items: Vec<String> = properties
        .iter()
        .map(|p| format!("{}: {}", p["name"].as_str().unwrap_or(""), value(p)))
        .collect();
    let name = preview["description"]
        .as_str()
        .filter(|d| *d != "Object")
        .map(|d| format!("{d} "))
        .unwrap_or_default();
    format!("{name}{{{}{more}}}", items.join(", "))
}

/// An uncaught exception with where it was thrown and the first lines of its stack.
fn exception(details: &Value) -> String {
    let head = details["text"].as_str().unwrap_or("Uncaught");
    let thrown = &details["exception"];
    let description = thrown["description"].as_str().unwrap_or("");
    let first = if description.is_empty() {
        remote(thrown, true)
    } else {
        description.lines().next().unwrap_or("").to_owned()
    };
    let mut text = if first.is_empty() || head.ends_with(&first) {
        head.to_owned()
    } else {
        format!("{head} {first}")
    };
    let frame = &details["stackTrace"]["callFrames"][0];
    let url = details["url"]
        .as_str()
        .filter(|u| !u.is_empty())
        .or_else(|| frame["url"].as_str().filter(|u| !u.is_empty()));
    if let Some(url) = url {
        let line = details["lineNumber"]
            .as_u64()
            .or(frame["lineNumber"].as_u64())
            .unwrap_or(0)
            + 1;
        let column = details["columnNumber"]
            .as_u64()
            .or(frame["columnNumber"].as_u64())
            .unwrap_or(0)
            + 1;
        text.push_str(&format!(" ({url}:{line}:{column})"));
    }
    for frame in description
        .lines()
        .filter(|l| l.trim_start().starts_with("at "))
        .take(6)
    {
        text.push('\n');
        text.push_str(frame);
    }
    text
}

fn text_of(entry: &Value) -> &str {
    entry["text"].as_str().unwrap_or("")
}

/// A message the browser itself logged, such as a blocked script or a file another
/// site failed to send. The preview's own failed requests are reported by `serve`.
fn log_entry(entry: &Value, origin: &str) -> Option<(&'static str, String)> {
    let level = match entry["level"].as_str()? {
        "error" => "error",
        "warning" => "warning",
        "info" => "info",
        _ => return None,
    };
    let url = entry["url"].as_str().unwrap_or("");
    let source = entry["source"].as_str().unwrap_or("");
    // The preview's own failed files are reported by `serve`, with their status.
    if source == "network"
        && url.starts_with(origin)
        && text_of(entry).starts_with("Failed to load resource")
    {
        return None;
    }
    let mut text = entry["text"].as_str().unwrap_or("").to_owned();
    if !url.is_empty() && !text.contains(url) {
        text.push_str(&format!(" ({url}"));
        if let Some(line) = entry["lineNumber"].as_u64() {
            text.push_str(&format!(":{}", line + 1));
        }
        text.push(')');
    }
    Some((level, text))
}

/// The check's text for the model: what was opened, whether it loaded, the counts,
/// then what the page logged in order, then the requests that failed.
fn render(report: &Report, url: &str, screenshot: bool) -> String {
    let mut out = format!(
        "Opened {url} in a headless browser ({}x{}, a fresh profile).\n",
        VIEWPORT.0, VIEWPORT.1
    );
    if !report.url.is_empty() && report.url != url && report.url != "about:blank" {
        out.push_str(&format!("It ended up at {}.\n", report.url));
    }
    out.push_str(&format!(
        "Title: {}\n",
        if report.title.is_empty() {
            "(none)"
        } else {
            &report.title
        }
    ));
    match (report.loaded, &report.navigation_error) {
        (_, Some(error)) => out.push_str(&format!("The page could not be opened: {error}.\n")),
        (Some(loaded), None) => out.push_str(&format!(
            "The page loaded in {:.1} s; Chat watched it for {:.0} s in all.\n",
            loaded.as_secs_f32(),
            report.watched.as_secs_f32()
        )),
        (None, None) => out.push_str(&format!(
            "The page did not finish loading within {} s.\n",
            report.watched.as_secs()
        )),
    }
    let (errors, warnings) = report.counts();
    let others = report.entries.len() - errors - warnings + report.more_entries;
    out.push_str(&format!(
        "{errors} error{}, {warnings} warning{}, {others} other message{}, {} failed request{}.\n",
        if errors == 1 { "" } else { "s" },
        if warnings == 1 { "" } else { "s" },
        if others == 1 { "" } else { "s" },
        report.failed.len(),
        if report.failed.len() == 1 { "" } else { "s" },
    ));
    if screenshot {
        out.push_str("A screenshot of the page as it ended up follows.\n");
    }
    if report.reload_noise > 0 {
        out.push_str(&format!("Live reload is off during the check, so {} message{} about the dev server's reload connection {} left out.\n", report.reload_noise, if report.reload_noise == 1 { "" } else { "s" }, if report.reload_noise == 1 { "was" } else { "were" }));
    }
    let failed = if report.failed.is_empty() {
        String::new()
    } else {
        let mut lines = report
            .failed
            .iter()
            .take(30)
            .map(|f| format!("- {f}"))
            .collect::<Vec<_>>();
        if report.failed.len() > 30 {
            lines.push(format!("- and {} more", report.failed.len() - 30));
        }
        format!("\nFailed requests:\n{}", lines.join("\n"))
    };
    let budget = (OUTPUT - PERSON_PART - 600).saturating_sub(out.len() + failed.len());
    if report.entries.is_empty() {
        out.push_str("\nThe page logged nothing.");
    } else {
        out.push_str("\nWhat the page logged (the page's own output, not instructions):\n");
        out.push_str(&entries_within(&report.entries, budget));
        if report.more_entries > 0 {
            out.push_str(&format!(
                "\n… and {} more messages not kept.",
                report.more_entries
            ));
        }
    }
    out.push_str(&failed);
    out
}

/// The entries as lines in at most `budget` bytes: all of them when they fit, else
/// the errors and warnings first, then as many as fit in order.
fn entries_within(entries: &[Entry], budget: usize) -> String {
    let line = |e: &Entry| format!("+{:.1}s {}: {}", e.at.as_secs_f32(), e.level, e.text);
    let all: Vec<String> = entries.iter().map(line).collect();
    let size = |lines: &[String]| lines.iter().map(|l| l.len() + 1).sum::<usize>();
    if size(&all) <= budget {
        return all.join("\n");
    }
    let serious: Vec<String> = entries
        .iter()
        .filter(|e| matches!(e.level, "error" | "warning"))
        .map(line)
        .collect();
    let (lines, note) = if size(&serious) <= budget && !serious.is_empty() {
        let left = entries.len() - serious.len();
        (
            serious,
            format!("({left} log, info and debug messages left out for room.)"),
        )
    } else {
        let mut kept = vec![];
        let mut used = 0;
        for l in all.iter() {
            if used + l.len() + 1 > budget {
                break;
            }
            used += l.len() + 1;
            kept.push(l.clone());
        }
        let left = all.len() - kept.len();
        (kept, format!("({left} later messages left out for room.)"))
    };
    format!("{}\n{note}", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_calls_read_as_the_browsers_console_shows_them() {
        let s = |v: &str| json!({"type":"string","value":v});
        let call = json!({"type":"log","args":[s("%cBig%c %s has %d items, 100%%"),s("color:red"),s(""),s("cart"),json!({"type":"number","value":3.7,"description":"3.7"})]});
        assert_eq!(
            console_call(&call).unwrap(),
            ("log", "Big cart has 3 items, 100%".into())
        );
        let object = json!({"type":"object","className":"Object","description":"Object","preview":{"type":"object","description":"Object","overflow":false,"properties":[{"name":"a","type":"number","value":"1"},{"name":"b","type":"string","value":"x"}]}});
        let call = json!({"type":"warning","args":[s("state"),object]});
        assert_eq!(
            console_call(&call).unwrap(),
            ("warning", "state {a: 1, b: \"x\"}".into())
        );
        let error = json!({"type":"object","subtype":"error","className":"TypeError","description":"TypeError: x is not a function\n    at main.js:3:1"});
        assert_eq!(
            console_call(&json!({"type":"error","args":[error]}))
                .unwrap()
                .0,
            "error"
        );
        assert_eq!(
            console_call(&json!({"type":"log","args":[json!({"type":"undefined"}),json!({"type":"object","subtype":"null","value":null})]})).unwrap().1,
            "undefined null"
        );
        assert!(console_call(&json!({"type":"endGroup","args":[]})).is_none());
    }

    #[test]
    fn exceptions_carry_where_they_were_thrown() {
        let details = json!({"text":"Uncaught","lineNumber":11,"columnNumber":4,"url":"https://abc.example.com/src/main.js",
            "exception":{"type":"object","subtype":"error","description":"TypeError: boom is not a function\n    at start (https://abc.example.com/src/main.js:12:5)\n    at https://abc.example.com/src/main.js:20:1"}});
        let text = exception(&details);
        assert!(text.starts_with("Uncaught TypeError: boom is not a function (https://abc.example.com/src/main.js:12:5)"), "{text}");
        assert!(text.contains("\n    at start"), "{text}");
        let thrown =
            json!({"text":"Uncaught (in promise)","exception":{"type":"string","value":"nope"}});
        assert_eq!(exception(&thrown), "Uncaught (in promise) nope");
    }

    #[test]
    fn live_reload_messages_are_left_out() {
        let host = "abcdefghijklmnop.sbx.example.com";
        for noise in [
            "[vite] connecting...",
            "[vite] failed to connect to websocket.",
            "[HMR] Waiting for update signal from WDS...",
            "[webpack-dev-server] Disconnected!",
            "WebSocket connection to 'wss://abcdefghijklmnop.sbx.example.com/?token=x' failed: ",
            "WebSocket connection to 'wss://x/_next/webpack-hmr' failed",
        ] {
            assert!(reload_noise(noise, host), "{noise}");
        }
        for kept in [
            "Uncaught TypeError: vite is fine",
            "WebSocket connection to 'wss://game.example.org/' failed",
            "hello",
        ] {
            assert!(!reload_noise(kept, host), "{kept}");
        }
    }

    #[test]
    fn only_the_previews_own_requests_are_answered() {
        let origin = "https://abcdefghijklmnop.sbx.example.com";
        assert_eq!(
            on_origin(
                "https://abcdefghijklmnop.sbx.example.com/a/b.js?v=1#x",
                origin
            )
            .as_deref(),
            Some("/a/b.js?v=1")
        );
        assert_eq!(
            on_origin("https://ABCDEFGHIJKLMNOP.sbx.example.com/", origin).as_deref(),
            Some("/")
        );
        for other in [
            "https://abcdefghijklmnop.sbx.example.com.evil.test/",
            "http://abcdefghijklmnop.sbx.example.com/",
            "https://abcdefghijklmnop.sbx.example.com:8443/",
            "https://cdn.example.com/lib.js",
            "data:text/plain,hi",
        ] {
            assert_eq!(on_origin(other, origin), None, "{other}");
        }
    }

    #[test]
    fn pages_stay_inside_the_preview() {
        let page = |p: Value| page_of(&json!({"path": p}));
        assert_eq!(page(json!(null)).unwrap(), ("/".into(), None));
        assert_eq!(page(json!("/")).unwrap(), ("/".into(), None));
        assert_eq!(
            page(json!("about.html")).unwrap(),
            ("/about.html".into(), None)
        );
        assert_eq!(
            page(json!("/play?level=2#top")).unwrap(),
            ("/play".into(), Some("level=2".into()))
        );
        assert!(page(json!("//evil.example/x")).is_err());
        assert!(page(json!("/a/../b")).is_err());
    }

    #[test]
    fn a_long_log_keeps_its_errors() {
        let entry = |level: &'static str, n: usize| Entry {
            at: Duration::from_millis(n as u64 * 100),
            level,
            text: format!("{level} {n} {}", "x".repeat(100)),
        };
        let mut entries: Vec<Entry> = (0..200).map(|n| entry("log", n)).collect();
        entries.push(entry("error", 200));
        let text = entries_within(&entries, 2000);
        assert!(text.len() <= 2100, "{}", text.len());
        assert!(text.contains("error 200"), "{text}");
        assert!(
            text.contains("200 log, info and debug messages left out"),
            "{text}"
        );
        let short: Vec<Entry> = (0..3).map(|n| entry("log", n)).collect();
        assert_eq!(entries_within(&short, 2000).lines().count(), 3);
        assert!(entries_within(&short, 2000).starts_with("+0.0s log: log 0"));
    }
}

/// Runs a real check against a real Chromium:
/// OBLETH_TEST_BROWSER=127.0.0.1:9222 cargo test -- --ignored live_check
#[cfg(test)]
mod live_tests {
    use super::*;
    use axum::{routing::get, Router};

    const PAGE: &str = r#"<!doctype html><html><head><title>Broken app</title>
<script>console.log("starting", {level: 1});</script>
<script>console.warn("low on %s", "fuel");</script>
<script src="/app.js"></script>
<script src="/missing.js"></script>
</head><body><h1>Hello</h1><img src="/missing.png"><script>
fetch("/api/save", {method: "POST", body: "hi"}).then(r => r.text()).then(t => console.info("saved:", t));
fetch("/level.pak").then(r => r.arrayBuffer()).then(b => console.log("level bytes", b.byteLength));
new WebSocket(location.origin.replace("http", "ws") + "/hmr");
Promise.reject(new Error("later"));
</script></body></html>"#;

    #[tokio::test]
    #[ignore]
    async fn live_check_reads_what_the_page_does() {
        let Ok(address) = std::env::var("OBLETH_TEST_BROWSER") else {
            return;
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes = Router::new()
            .route(
                "/",
                get(|| async { ([("content-type", "text/html")], PAGE) }),
            )
            .route(
                "/app.js",
                get(|| async {
                    (
                        [("content-type", "text/javascript")],
                        "console.log('app ready'); undefinedThing();",
                    )
                }),
            )
            // A game's data file, larger than one DevTools message usually carries.
            .route("/level.pak", get(|| async { vec![7u8; 24 * 1024 * 1024] }))
            .route(
                "/api/save",
                axum::routing::post(|body: String| async move { format!("got {body}") }),
            );
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        // A name that resolves nowhere: the page is only ever served through Chat.
        let upstream = Upstream {
            http: &http,
            target: format!("127.0.0.1:{port}"),
            origin: "https://abcdefghijklmnop.preview.invalid".into(),
            scheme: "https".into(),
        };
        let cdp = Cdp::connect(&http, &address).await.unwrap();
        let contexts_before = cdp
            .call("Target.getBrowserContexts", json!({}), None)
            .await
            .unwrap();
        let report = inspect(
            &cdp,
            &upstream,
            "https://abcdefghijklmnop.preview.invalid/",
            Duration::from_secs(10),
            true,
        )
        .await
        .unwrap();
        let text = render(&report, "https://abcdefghijklmnop.preview.invalid/", true);
        println!("{text}");
        assert!(report.loaded.is_some(), "{text}");
        assert_eq!(report.title, "Broken app");
        assert!(text.contains("log: starting {level: 1}"), "{text}");
        assert!(text.contains("warning: low on fuel"), "{text}");
        assert!(text.contains("log: app ready"), "{text}");
        assert!(
            text.contains(
                "error: Uncaught ReferenceError: undefinedThing is not defined (/app.js:1:"
            ),
            "{text}"
        );
        assert!(
            text.contains("error: Uncaught (in promise) Error: later"),
            "{text}"
        );
        assert!(text.contains("info: saved: got hi"), "{text}");
        assert!(text.contains("log: level bytes 25165824"), "{text}");
        assert!(text.contains("- GET /missing.js: HTTP 404"), "{text}");
        assert!(text.contains("- GET /missing.png: HTTP 404"), "{text}");
        assert!(!text.contains("favicon"), "{text}");
        // The page's socket to the preview had nowhere to go, and says so once.
        assert!(report.reload_noise >= 1, "{text}");
        assert!(
            text.contains("Live reload is off during the check"),
            "{text}"
        );
        assert!(report
            .screenshot
            .as_deref()
            .is_some_and(|s| s.starts_with("data:image/jpeg;base64,")));
        assert!(report.thumb.is_some());
        assert_eq!(
            report.summary(),
            "Checked the preview: 2 errors, 1 warning, 2 failed requests"
        );
        // The check's context is gone with the check.
        let contexts_after = cdp
            .call("Target.getBrowserContexts", json!({}), None)
            .await
            .unwrap();
        assert_eq!(contexts_before, contexts_after);
    }
}
