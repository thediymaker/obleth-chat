//! Serves `https://<slug>.<preview domain>` from the workspace's dev server. Each
//! workspace gets its own origin, so app code never runs on Chat's origin, never
//! sees Chat's `__Host-` session cookie, and cannot read another workspace. Access
//! needs a host-only cookie minted from a one-minute ticket that Chat issues to the
//! workspace owner, or to anyone the owner shared the chat and its app with. Only Chat's
//! own page can redeem a ticket (a POST that the browser marks as coming from Chat's
//! origin), so a ticket sent to someone else opens nothing for them. Ticket and
//! cookie carry the Chat sign-in they came from, so signing out, revoking that
//! session, disabling the account or unsharing the chat ends preview access within
//! seconds, and closes open WebSockets within a minute.
//!
//! Someone who opens another person's app gets the app, not the project behind it or
//! their own sign-ins handed to it: `refused_path` keeps hidden files and attachments
//! back, and the app's server is sent only the cookies it set itself (`own_cookies`).
//!
//! The address itself can be shared: opened in a tab without the cookie, or while
//! the workspace sleeps, it sends the browser to Chat's `/preview/<slug>` page, which
//! signs the person in, wakes the workspace, redeems a ticket and comes back.
use super::Sandboxes;
use crate::error::ApiError;
use axum::{
    body::Body,
    extract::{ws::WebSocketUpgrade, FromRequestParts, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use uuid::Uuid;

pub const ENTER: &str = "enter";
/// Why a preview does not open for someone: the same words whether it was never
/// shared with them or no longer exists, so its address tells a stranger nothing.
pub const NOT_VIEWABLE: &str =
    "This preview is not shared with you, or it no longer exists. Ask its owner to share the chat it belongs to.";
const VIEW: &str = "view";
const COOKIE: &str = "obleth_preview";
/// The cookie's name on https, where the prefix stops sibling hosts shadowing it.
const HOST_COOKIE: &str = "__Host-obleth_preview";
const VIEW_SECONDS: u64 = 3600;
/// A page load renews a cookie with less than this left, so an open preview keeps
/// working while the sign-in it came from lasts.
const RENEW_SECONDS: u64 = 1800;
/// How long a confirmed sign-in is trusted for proxied requests, so a page's many
/// assets do not each check the session.
const SIGN_IN_CHECK: Duration = Duration::from_secs(5);
/// How often an open WebSocket checks that its sign-in is still live.
const SOCKET_CHECK: Duration = Duration::from_secs(60);

/// Where the preview's own origin serves Chat's picker script (see `pick.js`).
const PICK_PATH: &str = "/__obleth/pick.js";
/// Added after a page opened in Chat's frame, so the person can point at an element.
/// A tag after the end of the document is still run, and adding it there keeps the
/// page streaming as the app sends it.
const PICK_TAG: &str = "\n<script src=\"/__obleth/pick.js\" defer data-obleth></script>";
/// Where the preview's own origin serves Chat's console script (see `console.js`).
const CONSOLE_PATH: &str = "/__obleth/console.js";
/// Added at the start of a page opened in Chat's frame, right after its doctype, so
/// it runs before the app's own scripts and sees the errors they throw as they start.
const CONSOLE_TAG: &[u8] = b"<script src=\"/__obleth/console.js\" data-obleth></script>";
/// How much of a page's start is held back to find its doctype; past this the page
/// streams on as it is.
const HEAD_SCAN: usize = 1024;

/// One of Chat's scripts for the frame, set to talk to this Chat's page and no other.
fn chat_script(sb: &Sandboxes, source: &str) -> Response {
    let origin = serde_json::to_string(&sb.config().chat_origin).unwrap_or_default();
    let script = source.replace("\"__CHAT_ORIGIN__\"", &origin);
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "private, max-age=300"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        script,
    )
        .into_response()
}

/// Whether the browser asks for a page to show in a frame or a tab, not a fetch
/// the app's own script makes (which must get exactly what the app sent).
fn asks_for_page(method: &Method, headers: &HeaderMap) -> bool {
    *method == Method::GET
        && headers
            .get("sec-fetch-dest")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|dest| dest == "iframe" || dest == "document")
}

/// Whether an answer is a whole HTML page as the app wrote it: not a part of one,
/// not compressed.
fn is_page(status: StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
    let value = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    status == StatusCode::OK
        && value(header::CONTENT_TYPE)
            .is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/html"))
        && value(header::CONTENT_ENCODING).is_none_or(|e| e.eq_ignore_ascii_case("identity"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Who a ticket or view cookie was issued to, and the Chat sign-in it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Grant {
    pub user: Uuid,
    pub session: Uuid,
}

pub fn sign(key: &[u8], purpose: &str, slug: &str, grant: Grant, seconds: u64) -> String {
    let payload = URL_SAFE_NO_PAD.encode(
        json!({"p":purpose,"s":slug,"u":grant.user,"a":grant.session,"e":now() + seconds})
            .to_string(),
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(payload.as_bytes());
    format!(
        "{payload}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}

/// Returns who a token was issued to when it is authentic, unexpired, and for this
/// purpose and workspace.
pub fn verify(key: &[u8], token: &str, purpose: &str, slug: &str) -> Option<Grant> {
    verify_until(key, token, purpose, slug).map(|(grant, _)| grant)
}

/// `verify`, with when the token expires (seconds since the epoch).
fn verify_until(key: &[u8], token: &str, purpose: &str, slug: &str) -> Option<(Grant, u64)> {
    let (payload, signature) = token.split_once('.')?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&URL_SAFE_NO_PAD.decode(signature).ok()?)
        .ok()?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    let expires = claims["e"].as_u64()?;
    if claims["p"] != purpose || claims["s"] != slug || expires <= now() {
        return None;
    }
    Some((
        Grant {
            user: claims["u"].as_str()?.parse().ok()?,
            session: claims["a"].as_str()?.parse().ok()?,
        },
        expires,
    ))
}

/// Whether the sign-in behind a grant is still live, noting its use if so. Who may see
/// which preview is `Sandboxes::viewable`'s answer, asked on every request.
async fn still_signed_in(sb: &Sandboxes, grant: Grant) -> Result<bool, ApiError> {
    if let Some(grants) = sb.inner.grants.get() {
        if !grants.confirm(grant.session).await? {
            return Ok(false);
        }
    }
    let passwords = sb
        .inner
        .password_sessions
        .load(std::sync::atomic::Ordering::Relaxed);
    let owner = crate::auth::session_owner(&sb.inner.pool, grant.session, passwords).await?;
    let live = owner.is_some_and(|who| who.id == grant.user);
    if live {
        // A preview left open on its own, page or WebSocket, is a use of the sign-in.
        crate::auth::note_use(&sb.inner.pool, grant.session).await;
    }
    Ok(live)
}

/// `still_signed_in`, trusting a confirmation for `SIGN_IN_CHECK`.
async fn signed_in(sb: &Sandboxes, grant: Grant) -> Result<bool, ApiError> {
    let fresh = sb
        .inner
        .sign_ins
        .lock()
        .unwrap()
        .get(&grant)
        .is_some_and(|at| at.elapsed() < SIGN_IN_CHECK);
    if fresh {
        return Ok(true);
    }
    let live = still_signed_in(sb, grant).await?;
    let mut sign_ins = sb.inner.sign_ins.lock().unwrap();
    sign_ins.retain(|_, at| at.elapsed() < SIGN_IN_CHECK);
    if live {
        sign_ins.insert(grant, Instant::now());
    }
    Ok(live)
}

fn cookie_name(sb: &Sandboxes) -> &'static str {
    if sb.config().preview_scheme == "https" {
        HOST_COOKIE
    } else {
        COOKIE
    }
}

/// The workspace slug when the request is addressed to a preview host.
fn preview_slug(headers: &HeaderMap, domain: &str, suffix: &str) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let host = host.rsplit_once(':').map_or(host, |(name, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            name
        } else {
            host
        }
    });
    let slug = host
        .to_ascii_lowercase()
        .strip_suffix(&format!("{suffix}.{domain}"))?
        .to_owned();
    (slug.len() == 16
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
    .then_some(slug)
}

/// Outermost middleware: preview hosts never reach Chat's own routes.
pub async fn dispatch(
    State(sandboxes): State<Option<Sandboxes>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(sb) = sandboxes else {
        return next.run(request).await;
    };
    let Some(domain) = sb.config().preview_domain.clone() else {
        return next.run(request).await;
    };
    let Some(slug) = preview_slug(request.headers(), &domain, &sb.config().preview_suffix) else {
        if request
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h.to_ascii_lowercase().contains(&domain))
        {
            return page(
                StatusCode::NOT_FOUND,
                "This preview address does not exist.",
                &sb,
            );
        }
        return next.run(request).await;
    };
    match serve(&sb, &slug, request).await {
        Ok(response) => response,
        Err(error) => page(error.0, &error.1, &sb),
    }
}

fn page(status: StatusCode, message: &str, sb: &Sandboxes) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Preview</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#09090b;color:#a1a1aa;font:14px system-ui,sans-serif}}p{{max-width:28rem;text-align:center;padding:0 16px}}</style><p>{}</p>",
        message.replace('&', "&amp;").replace('<', "&lt;")
    );
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response();
    frame_headers(response.headers_mut(), sb);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn frame_headers(headers: &mut HeaderMap, sb: &Sandboxes) {
    if let Ok(value) =
        HeaderValue::from_str(&format!("frame-ancestors {}", sb.config().chat_origin))
    {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
    headers.remove(header::X_FRAME_OPTIONS);
    // Same-origin requests keep their Origin, which `cross_origin` checks.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
}

/// Whether a request that may change something comes from a page other than the
/// preview itself, such as another workspace's preview under the same domain,
/// which browsers treat as the same site and send the preview cookie from.
fn cross_origin(headers: &HeaderMap, origin: &str) -> bool {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(site) = value("sec-fetch-site") {
        return site != "same-origin";
    }
    value(header::ORIGIN.as_str()).is_some_and(|sent| sent != origin)
}

/// Whether the browser asks for a page to show in a tab, not in a frame and not for
/// a script: only such a request can be sent through Chat and back.
fn opened_in_tab(method: &Method, headers: &HeaderMap) -> bool {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    *method == Method::GET
        && match value("sec-fetch-dest") {
            Some(dest) => dest == "document",
            None => value(header::ACCEPT.as_str()).is_some_and(|a| a.contains("text/html")),
        }
}

/// Sends a tab to Chat's page for this preview, which comes back to the same page
/// and query once the person may see it.
fn through_chat(sb: &Sandboxes, slug: &str, uri: &axum::http::Uri) -> Response {
    let mut back = url::form_urlencoded::Serializer::new(String::new());
    if uri.path() != "/" {
        back.append_pair("path", uri.path());
    }
    if let Some(query) = uri.query().filter(|q| !q.is_empty()) {
        back.append_pair("query", query);
    }
    let back = back.finish();
    let location = format!(
        "{}/preview/{slug}{}{back}",
        sb.config().chat_origin,
        if back.is_empty() { "" } else { "?" }
    );
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_owned())
}

/// Cookie header for the dev server, without Chat's preview cookie.
fn upstream_cookies(headers: &HeaderMap) -> Option<String> {
    let rest = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|pair| {
            let name = pair.split_once('=').map_or(*pair, |(name, _)| name);
            !pair.is_empty()
                && name != COOKIE
                && name != HOST_COOKIE
                && !name.trim_start_matches("__Host-").starts_with(MARK)
        })
        .collect::<Vec<_>>()
        .join("; ");
    (!rest.is_empty()).then_some(rest)
}

/// The start of the names of the cookies that vouch for an app's own (see `own_cookies`).
const MARK: &str = "obleth_app_";

/// What vouches for a cookie the app of workspace `slug` set: only Chat can make it,
/// and it fits that name with that value only.
fn mark(key: &[u8], slug: &str, name: &str, value: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    for part in ["app-cookie", slug, name] {
        mac.update(part.as_bytes());
        mac.update(&[0]);
    }
    mac.update(value.as_bytes());
    URL_SAFE_NO_PAD.encode(&mac.finalize().into_bytes()[..16])
}

/// The cookie that goes with an app's `cookie` (a Set-Cookie value `app_cookie` made)
/// when someone other than the owner is sent it, lasting as long as that one.
fn marker(sb: &Sandboxes, key: &[u8], slug: &str, cookie: &str) -> Option<HeaderValue> {
    let mut parts = cookie.split(';').map(str::trim);
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    let (mut path, mut lasts) = ("", String::new());
    for attribute in parts {
        let (key, value) = attribute.split_once('=').unwrap_or((attribute, ""));
        match key.trim().to_ascii_lowercase().as_str() {
            "path" => path = value.trim(),
            "max-age" | "expires" => lasts.push_str(&format!("; {attribute}")),
            _ => {}
        }
    }
    // One marker for each cookie the browser keeps, which it tells apart by name and path.
    let which = mark(key, slug, name, &format!("path {path}"));
    let (prefix, secure) = if sb.config().preview_scheme == "https" {
        ("__Host-", "; Secure")
    } else {
        ("", "")
    };
    HeaderValue::from_str(&format!(
        "{prefix}{MARK}{which}={}; Path=/; HttpOnly; SameSite=Lax{lasts}{secure}",
        mark(key, slug, name, value)
    ))
    .ok()
}

/// Cookie header for the dev server of someone else's app: only the cookies that app
/// set through this proxy, unchanged. The browser also sends the preview's address what
/// other sites set for a domain they share with it, such as an organisation's sign-in,
/// and the app's owner must not receive those. A cookie the page's own script set or
/// changed stays in the page.
fn own_cookies(headers: &HeaderMap, key: &[u8], slug: &str) -> Option<String> {
    let all: Vec<(&str, &str)> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .collect();
    let is_marker = |name: &str| name.trim_start_matches("__Host-").starts_with(MARK);
    let marks: std::collections::HashSet<&str> = all
        .iter()
        .filter(|(name, _)| is_marker(name))
        .map(|(_, value)| *value)
        .collect();
    let own = all
        .iter()
        .filter(|(name, value)| {
            !is_marker(name) && marks.contains(mark(key, slug, name, value).as_str())
        })
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");
    (!own.is_empty()).then_some(own)
}

/// Headers a sign-in proxy in front of Chat adds to say who the person is. They are for
/// Chat's side, never for an app in a workspace.
fn names_the_person(header: &str) -> bool {
    const STARTS: [&str; 9] = [
        "cf-access-",
        "x-auth-request-",
        "x-forwarded-access-token",
        "x-forwarded-email",
        "x-forwarded-groups",
        "x-forwarded-preferred-username",
        "x-forwarded-user",
        "x-goog-iap-",
        "x-goog-authenticated-user-",
    ];
    const MORE: [&str; 6] = [
        "remote-",
        "x-amzn-oidc-",
        "x-authentik-",
        "x-ms-client-principal",
        "x-ms-token-",
        "x-pomerium-",
    ];
    STARTS.iter().chain(&MORE).any(|s| header.starts_with(s))
}

/// Hidden names an app's own pages load while it is being developed.
const SHOWN_HIDDEN: [&str; 11] = [
    ".well-known",
    ".vite",
    ".pnpm",
    ".yarn",
    ".svelte-kit",
    ".nuxt",
    ".astro",
    ".tanstack",
    ".react-router",
    ".angular",
    ".vinxi",
];

/// Why a path is not served to someone who opens another person's app.
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    /// A hidden file, such as .env or anything in .git.
    Hidden,
    /// Under uploads/, where Chat puts the chat's attachments: the file asked for. The
    /// chat decides which of them its readers see.
    Upload(String),
    /// Under a folder called uploads further in, which is the same one when the app has a
    /// base path (`/my-repo/uploads/x`) and may as well be a page of the app's own: the
    /// file asked for. Refused only when it is an attachment the chat does not show.
    UploadBelow(String),
}

/// What a dev or file server would make of a request's path, when it is one that
/// readers of a shared app do not get. Such servers hand out the project's files.
fn refused_path(path: &str, slug: &str) -> Option<Refused> {
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned();
    let mut parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts
        .iter()
        .any(|part| part.starts_with('.') && !SHOWN_HIDDEN.contains(part))
    {
        return Some(Refused::Hidden);
    }
    // Vite serves files by their full path too, such as /@fs/workspace/<slug>/uploads/x.
    if let Some(at) = parts.iter().rposition(|part| *part == slug) {
        parts.drain(..=at);
    }
    while matches!(parts.first(), Some(&"@fs" | &"@id")) {
        parts.remove(0);
    }
    let folder = crate::attachments::workspace::FOLDER;
    if parts.first() == Some(&folder) {
        return Some(Refused::Upload(parts[1..].join("/")));
    }
    // An attachment's name is one part, so only the last one can be it.
    match parts.as_slice() {
        [.., above, name] if *above == folder => Some(Refused::UploadBelow((*name).to_owned())),
        _ => None,
    }
}

/// Refuses someone other than the owner the project's private files.
async fn check_path(sb: &Sandboxes, sandbox: &super::Sandbox, path: &str) -> Result<(), ApiError> {
    let attachment = |name: String| async move {
        crate::attachments::workspace::shown(
            &sb.inner.pool,
            sandbox.owner_id,
            sandbox.conversation_id,
            &name,
        )
        .await
    };
    let shown = match refused_path(path, &sandbox.slug) {
        None => true,
        Some(Refused::Hidden) => false,
        Some(Refused::Upload(name)) => attachment(name).await? == Some(true),
        Some(Refused::UploadBelow(name)) => attachment(name).await? != Some(false),
    };
    if shown {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::NOT_FOUND,
        "This file is not shared with the app. Only the app's owner can open hidden files and what is in uploads/.",
    ))
}

/// A dev server's Set-Cookie made host-only, so it never reaches other hosts under
/// the preview domain. Cookies named like Chat's own are dropped.
pub(super) fn app_cookie(value: &str) -> Option<String> {
    let mut parts = value.split(';').map(str::trim);
    let pair = parts.next()?;
    let name = pair
        .split_once('=')
        .map_or(pair, |(name, _)| name)
        .trim()
        .to_ascii_lowercase();
    if name == COOKIE
        || name.starts_with(MARK)
        || name.starts_with("__host-obleth")
        || name.starts_with("__secure-obleth")
    {
        return None;
    }
    let attributes = parts.filter(|attribute| {
        let key = attribute.split_once('=').map_or(*attribute, |(key, _)| key);
        !attribute.is_empty() && !key.trim().eq_ignore_ascii_case("domain")
    });
    Some(
        std::iter::once(pair)
            .chain(attributes)
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// A page inside the preview to land on: a path in the project, never another site.
pub fn landing(path: &str) -> Option<String> {
    let path = path.trim();
    let path = path
        .strip_prefix("/workspace/")
        .map_or(path.to_owned(), |rest| match rest.split_once('/') {
            Some((_, inside)) => format!("/{inside}"),
            None => "/".into(),
        });
    let path = if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    };
    let safe = path.len() <= 1024
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.split('/').any(|part| part == "..")
        && !path.chars().any(char::is_control);
    (safe && path != "/").then_some(path)
}

/// The address within the preview to open: a page `landing` accepts (or the home
/// page) and the query string a shared address carried, which stays on the
/// preview's own origin whatever it holds.
pub fn address(path: &str, query: &str) -> String {
    let path = landing(path).map_or_else(|| "/".into(), |p| encode_path(&p));
    let query = query.trim_start_matches('?');
    let kept = !query.is_empty()
        && query.len() <= 2048
        && !query.contains('#')
        && !query.chars().any(|c| c.is_control() || c.is_whitespace());
    if kept {
        format!("{path}?{query}")
    } else {
        path
    }
}

/// Percent-encodes a path for a URL, keeping its slashes.
pub fn encode_path(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The preview cookie for a grant, valid for `VIEW_SECONDS`.
fn view_cookie(sb: &Sandboxes, key: &[u8], slug: &str, grant: Grant) -> Option<HeaderValue> {
    let secure = if sb.config().preview_scheme == "https" {
        "; Secure"
    } else {
        ""
    };
    let value = sign(key, VIEW, slug, grant, VIEW_SECONDS);
    let name = cookie_name(sb);
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={VIEW_SECONDS}{secure}"
    ))
    .ok()
}

/// Redeems a ticket for the preview cookie. Chat's page sends the ticket with a
/// credentialed `fetch`, which always carries Chat's origin; a link or form on any
/// other page cannot, so a ticket only ever opens the preview for its owner's browser.
async fn enter(sb: &Sandboxes, slug: &str, key: &[u8], request: Request) -> Response {
    let chat = sb.config().chat_origin.clone();
    let from_chat = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        == Some(chat.as_str());
    if request.method() != Method::POST || !from_chat {
        return page(
            StatusCode::FORBIDDEN,
            "Open this preview from its conversation in Chat.",
            sb,
        );
    }
    let answer = |status: StatusCode, body: Value, cookie: Option<HeaderValue>| {
        let mut response = (status, axum::Json(body)).into_response();
        let headers = response.headers_mut();
        if let Ok(origin) = HeaderValue::from_str(&chat) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("origin"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(cookie) = cookie {
            headers.insert(header::SET_COOKIE, cookie);
        }
        response
    };
    let expired = || {
        answer(
            StatusCode::FORBIDDEN,
            json!({"error":{"message":"This preview link has expired. Reopen the preview."}}),
            None,
        )
    };
    let Ok(body) = axum::body::to_bytes(request.into_body(), 8 * 1024).await else {
        return expired();
    };
    let ticket = url::form_urlencoded::parse(&body)
        .find(|(name, _)| name == "ticket")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let Some(grant) = verify(key, &ticket, ENTER, slug) else {
        return expired();
    };
    match still_signed_in(sb, grant).await {
        Ok(true) => answer(
            StatusCode::OK,
            json!({"ok": true}),
            view_cookie(sb, key, slug, grant),
        ),
        Ok(false) => expired(),
        Err(error) => answer(error.0, json!({"error":{"message":error.1}}), None),
    }
}

/// Whether a request should renew a view cookie expiring at `expires`: a page load,
/// as opposed to an asset or an API call, once less than `RENEW_SECONDS` is left.
fn renews(method: &Method, headers: &HeaderMap, expires: u64) -> bool {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let page = match value("sec-fetch-dest") {
        Some(dest) => dest == "document" || dest == "iframe",
        None => value(header::ACCEPT.as_str()).is_some_and(|a| a.contains("text/html")),
    };
    *method == Method::GET && page && expires.saturating_sub(now()) < RENEW_SECONDS
}

async fn serve(sb: &Sandboxes, slug: &str, request: Request) -> Result<Response, ApiError> {
    let key = sb.key().await?.to_vec();
    if request.uri().path() == "/__obleth/enter" {
        return Ok(enter(sb, slug, &key, request).await);
    }
    // A page opened in a tab goes through Chat, which signs the person in, wakes the
    // workspace and comes back with the cookie. Anything else, such as a frame or a
    // script's request, gets the reason.
    let in_tab = opened_in_tab(request.method(), request.headers());
    let signed_out = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Open this preview from its conversation in Chat.",
        )
    };
    let viewer = match cookie(request.headers(), cookie_name(sb))
        .and_then(|token| verify_until(&key, &token, VIEW, slug))
    {
        Some((grant, expires)) if signed_in(sb, grant).await? => Some((grant, expires)),
        _ => None,
    };
    let Some((grant, expires)) = viewer else {
        return if in_tab {
            Ok(through_chat(sb, slug, request.uri()))
        } else {
            Err(signed_out())
        };
    };
    // Chat's own scripts for the frame; the app never sees these paths.
    if request.uri().path() == PICK_PATH {
        return Ok(chat_script(sb, include_str!("pick.js")));
    }
    if request.uri().path() == CONSOLE_PATH {
        return Ok(chat_script(sb, include_str!("console.js")));
    }
    let sandbox = sb
        .viewable(slug, grant.user)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NOT_VIEWABLE))?;
    let address = match (
        sandbox.pod_ip.clone(),
        sandbox.preview_port,
        sandbox.status.as_str(),
    ) {
        (Some(ip), Some(port), "running") => Some((ip, port)),
        _ => None,
    };
    // The address on record may since have gone to another pod.
    let address = match address {
        Some(address) if sb.confirm_pod(&sandbox).await? => address,
        _ if in_tab => return Ok(through_chat(sb, slug, request.uri())),
        _ => {
            return Err(ApiError::unavailable(
                "The preview is not running. Ask the assistant to start it.",
            ))
        }
    };
    let (ip, port) = address;
    let origin = sb.preview_origin(&sandbox).unwrap_or_default();
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if !safe && cross_origin(request.headers(), &origin) {
        return Err(ApiError::denied(
            "Only the preview itself can send this request.",
        ));
    }
    // Someone else's app is served without the project's private files.
    let reader = grant.user != sandbox.owner_id;
    if reader {
        check_path(sb, &sandbox, request.uri().path()).await?;
    }
    sb.touch(&sandbox).await;
    let visit = Visit {
        key: &key,
        slug,
        reader,
    };
    // An IPv6 address goes in brackets, as an address with a port needs.
    let target = if ip.contains(':') {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    };
    let is_upgrade = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if is_upgrade {
        return websocket(sb, &sandbox, &target, request, grant, expires, visit).await;
    }
    let renew = renews(request.method(), request.headers(), expires)
        .then(|| view_cookie(sb, &key, slug, grant))
        .flatten();
    let mut response = proxy(sb, &target, request, visit).await?;
    if let Some(cookie) = renew {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

pub(super) const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Whose app a request is for, and whether it comes from someone other than its owner.
#[derive(Clone, Copy)]
struct Visit<'a> {
    key: &'a [u8],
    slug: &'a str,
    reader: bool,
}

impl Visit<'_> {
    /// The Cookie header the app's server is sent.
    fn cookies(&self, headers: &HeaderMap) -> Option<String> {
        if self.reader {
            own_cookies(headers, self.key, self.slug)
        } else {
            upstream_cookies(headers)
        }
    }
}

async fn proxy(
    sb: &Sandboxes,
    target: &str,
    request: Request,
    visit: Visit<'_>,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let url = format!("http://{target}{path}");
    let mut upstream = sb.http().request(parts.method.clone(), url);
    // A page for the frame gets the picker added, which needs it uncompressed.
    let page = asks_for_page(&parts.method, &parts.headers);
    for (name, value) in &parts.headers {
        if HOP.contains(&name.as_str())
            || name == header::COOKIE
            || names_the_person(name.as_str())
            || (page && name == header::ACCEPT_ENCODING)
        {
            continue;
        }
        upstream = upstream.header(name, value);
    }
    if let Some(cookies) = visit.cookies(&parts.headers) {
        upstream = upstream.header(header::COOKIE, cookies);
    }
    if let Some(host) = parts.headers.get(header::HOST) {
        upstream = upstream.header("x-forwarded-host", host);
    }
    upstream = upstream.header("x-forwarded-proto", sb.config().preview_scheme.as_str());
    let response = upstream
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await
        .map_err(|_| {
            ApiError::upstream(
                "The preview server did not answer. Check the server logs in the conversation.",
            )
        })?;
    let pick = page && is_page(response.status(), response.headers());
    let mut builder = Response::builder().status(response.status());
    for (name, value) in response.headers() {
        // With the picker's tag after it, the page is longer than the app said.
        if HOP.contains(&name.as_str()) || (pick && name == header::CONTENT_LENGTH) {
            continue;
        }
        if name == header::SET_COOKIE {
            let Some(cookie) = value.to_str().ok().and_then(app_cookie) else {
                continue;
            };
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                builder = builder.header(name, value);
                if visit.reader {
                    if let Some(marker) = marker(sb, visit.key, visit.slug, &cookie) {
                        builder = builder.header(name, marker);
                    }
                }
            }
            continue;
        }
        builder = builder.header(name, value);
    }
    let body = if pick {
        Body::from_stream(
            with_console(response.bytes_stream()).chain(futures_util::stream::once(
                std::future::ready(Ok(axum::body::Bytes::from_static(PICK_TAG.as_bytes()))),
            )),
        )
    } else {
        Body::from_stream(response.bytes_stream())
    };
    let mut out = builder.body(body).map_err(|_| ApiError::internal())?;
    frame_headers(out.headers_mut(), sb);
    Ok(out)
}

/// Where the console's tag goes in the start of a page.
#[derive(Debug, PartialEq, Eq)]
enum Spot {
    /// Before this byte.
    At(usize),
    /// Not known yet: wait for more of the page.
    More,
    /// Nowhere: the page's start is not one Chat can safely add to.
    Nowhere,
}

/// Finds where the console's tag goes in `head`, the start of a page: right after
/// a doctype, after a byte order mark, whitespace, comments and an XML declaration
/// before it, or before the first other content when there is no doctype. A tag
/// before the doctype would put the page in quirks mode, so a doctype or comment
/// that does not end within `HEAD_SCAN` bytes leaves the page alone. `complete` says
/// the page holds no more than `head`.
fn console_spot(head: &[u8], complete: bool) -> Spot {
    const BOM: &[u8] = b"\xEF\xBB\xBF";
    let undecided = || {
        if complete || head.len() >= HEAD_SCAN {
            Spot::Nowhere
        } else {
            Spot::More
        }
    };
    let find = |from: usize, needle: &[u8]| {
        head[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|at| from + at)
    };
    let mut i = 0;
    if head.starts_with(BOM) {
        i = BOM.len();
    } else if BOM.starts_with(head) && !head.is_empty() {
        return undecided();
    }
    loop {
        while i < head.len() && head[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= head.len() {
            return if complete || head.len() >= HEAD_SCAN {
                Spot::At(i)
            } else {
                Spot::More
            };
        }
        let rest = &head[i..];
        let lower: Vec<u8> = rest.iter().take(9).map(u8::to_ascii_lowercase).collect();
        if rest.starts_with(b"<!--") {
            match find(i + 4, b"-->") {
                Some(end) => i = end + 3,
                None => return undecided(),
            }
        } else if rest.starts_with(b"<?") {
            match find(i + 2, b">") {
                Some(end) => i = end + 1,
                None => return undecided(),
            }
        } else if lower.starts_with(b"<!doctype") {
            return match find(i, b">") {
                Some(end) => Spot::At(end + 1),
                None => undecided(),
            };
        } else if rest.len() < 9
            && (b"<!doctype".starts_with(&lower) || b"<!--".starts_with(&lower))
        {
            // The start of a doctype or comment, cut off by the end of a chunk.
            return undecided();
        } else {
            return Spot::At(i);
        }
    }
}

/// A page's body with the console's tag added near its start. Only the start is held
/// back, until the place is found or `HEAD_SCAN` bytes have passed; the rest streams
/// through as the app sends it.
fn with_console<S, E>(
    stream: S,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Send
where
    S: futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Send + Unpin,
    E: Send,
{
    let place = |mut head: Vec<u8>, spot: Spot| {
        if let Spot::At(at) = spot {
            head.splice(at..at, CONSOLE_TAG.iter().copied());
        }
        axum::body::Bytes::from(head)
    };
    futures_util::stream::unfold(
        (stream, Some(Vec::new())),
        move |(mut stream, mut looking)| async move {
            let Some(head) = looking.as_mut() else {
                return stream.next().await.map(|item| (item, (stream, None)));
            };
            loop {
                match stream.next().await {
                    Some(Ok(chunk)) => {
                        head.extend_from_slice(&chunk);
                        match console_spot(head, false) {
                            Spot::More => continue,
                            spot => {
                                let head = std::mem::take(head);
                                return Some((Ok(place(head, spot)), (stream, None)));
                            }
                        }
                    }
                    Some(Err(error)) => return Some((Err(error), (stream, None))),
                    None => {
                        let head = std::mem::take(head);
                        if head.is_empty() {
                            return None;
                        }
                        let spot = console_spot(&head, true);
                        return Some((Ok(place(head, spot)), (stream, None)));
                    }
                }
            }
        },
    )
}

/// Relays a WebSocket to the dev server until either side closes it, the sign-in it
/// came from ends, or the preview cookie it was opened with expires.
async fn websocket(
    sb: &Sandboxes,
    sandbox: &super::Sandbox,
    target: &str,
    request: Request,
    grant: Grant,
    expires: u64,
    visit: Visit<'_>,
) -> Result<Response, ApiError> {
    // Only the preview page itself may open sockets to its dev server.
    let origin = sb.preview_origin(sandbox).unwrap_or_default();
    if request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        != Some(origin.as_str())
    {
        return Err(ApiError::denied("Cross-origin WebSocket refused"));
    }
    let (mut parts, _) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "/".into());
    let protocols: Vec<String> = parts
        .headers
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(',')
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut upstream = format!("ws://{target}{path}")
        .into_client_request()
        .map_err(|_| ApiError::bad("Invalid WebSocket address"))?;
    {
        let headers = upstream.headers_mut();
        if !protocols.is_empty() {
            if let Ok(value) = HeaderValue::from_str(&protocols.join(", ")) {
                headers.insert(header::SEC_WEBSOCKET_PROTOCOL, value);
            }
        }
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_str(&origin).map_err(|_| ApiError::internal())?,
        );
        if let Some(cookies) = visit
            .cookies(&parts.headers)
            .and_then(|c| HeaderValue::from_str(&c).ok())
        {
            headers.insert(header::COOKIE, cookies);
        }
    }
    let (server, handshake) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(upstream),
    )
    .await
    .map_err(|_| ApiError::upstream("The preview server did not answer the WebSocket"))?
    .map_err(|_| ApiError::upstream("The preview server refused the WebSocket"))?;
    let chosen = handshake
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| ApiError::bad("Invalid WebSocket request"))?;
    let upgrade = match chosen {
        Some(protocol) => upgrade.protocols([protocol]),
        None => upgrade,
    };
    let sb_watch = sb.clone();
    let slug = sandbox.slug.clone();
    let mut response = upgrade.on_upgrade(move |client| async move {
        let (mut client_tx, mut client_rx) = client.split();
        let (mut server_tx, mut server_rx) = server.split();
        let to_server = async {
            while let Some(Ok(message)) = client_rx.next().await {
                let message = match message {
                    axum::extract::ws::Message::Text(t) => {
                        tungstenite::Message::Text(t.as_str().into())
                    }
                    axum::extract::ws::Message::Binary(b) => tungstenite::Message::Binary(b),
                    axum::extract::ws::Message::Ping(p) => tungstenite::Message::Ping(p),
                    axum::extract::ws::Message::Pong(p) => tungstenite::Message::Pong(p),
                    axum::extract::ws::Message::Close(_) => break,
                };
                if server_tx.send(message).await.is_err() {
                    break;
                }
            }
        };
        let to_client = async {
            while let Some(Ok(message)) = server_rx.next().await {
                let message = match message {
                    tungstenite::Message::Text(t) => {
                        axum::extract::ws::Message::Text(t.as_str().into())
                    }
                    tungstenite::Message::Binary(b) => axum::extract::ws::Message::Binary(b),
                    tungstenite::Message::Ping(p) => axum::extract::ws::Message::Ping(p),
                    tungstenite::Message::Pong(p) => axum::extract::ws::Message::Pong(p),
                    tungstenite::Message::Close(_) | tungstenite::Message::Frame(_) => break,
                };
                if client_tx.send(message).await.is_err() {
                    break;
                }
            }
        };
        let watch = async {
            let lifetime = Duration::from_secs(expires.saturating_sub(now()));
            let deadline = tokio::time::Instant::now() + lifetime;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    _ = tokio::time::sleep(SOCKET_CHECK) => {}
                }
                // A failed check is not a sign-out or an unshare; the next one decides.
                if let Ok(false) = still_signed_in(&sb_watch, grant).await {
                    break;
                }
                if let Ok(None) = sb_watch.viewable(&slug, grant.user).await {
                    break;
                }
            }
        };
        tokio::select! { _ = to_server => {}, _ = to_client => {}, _ = watch => {} }
    });
    frame_headers(response.headers_mut(), sb);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_apps_cookie_is_vouched_for_by_name_value_and_workspace() {
        let key = [7u8; 32];
        let headers = |cookies: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookies.parse().unwrap());
            headers
        };
        let good = mark(&key, "abcdefghijklmnop", "sid", "1");
        let sent = |cookies: &str| own_cookies(&headers(cookies), &key, "abcdefghijklmnop");
        assert_eq!(
            sent(&format!(
                "sid=1; sid=2; other=1; __Host-obleth_app_x={good}"
            ))
            .as_deref(),
            Some("sid=1")
        );
        // Neither another workspace's marker nor one the page made up counts.
        let other = mark(&key, "bbcdefghijklmnop", "sid", "1");
        assert_eq!(sent(&format!("sid=1; obleth_app_x={other}")), None);
        assert_eq!(sent("sid=1; obleth_app_x=1"), None);
        // An app cannot set a marker itself.
        assert_eq!(app_cookie(&format!("obleth_app_x={good}; Path=/")), None);
    }

    #[test]
    fn landing_pages_stay_inside_the_preview() {
        assert_eq!(landing("about.html").as_deref(), Some("/about.html"));
        assert_eq!(landing("/docs/a b.html").as_deref(), Some("/docs/a b.html"));
        assert_eq!(
            landing("/workspace/site-1/pages/x.html").as_deref(),
            Some("/pages/x.html")
        );
        for bad in ["", "/", "//evil.example/x", "/a/../b", "/a\\b", "/a\nb"] {
            assert_eq!(landing(bad), None, "{bad:?}");
        }
        assert_eq!(encode_path("/docs/a b.html"), "/docs/a%20b.html");
    }

    #[test]
    fn tokens_are_bound_to_purpose_workspace_and_key() {
        let key = [7u8; 32];
        let user = Grant {
            user: Uuid::new_v4(),
            session: Uuid::new_v4(),
        };
        let token = sign(&key, ENTER, "abcdefghijklmnop", user, 60);
        assert_eq!(verify(&key, &token, ENTER, "abcdefghijklmnop"), Some(user));
        assert_eq!(verify(&key, &token, VIEW, "abcdefghijklmnop"), None);
        assert_eq!(verify(&key, &token, ENTER, "bbcdefghijklmnop"), None);
        assert_eq!(verify(&[8u8; 32], &token, ENTER, "abcdefghijklmnop"), None);
        let (payload, _) = token.split_once('.').unwrap();
        assert_eq!(
            verify(&key, &format!("{payload}.AAAA"), ENTER, "abcdefghijklmnop"),
            None
        );
        let expired = sign(&key, ENTER, "abcdefghijklmnop", user, 0);
        assert_eq!(verify(&key, &expired, ENTER, "abcdefghijklmnop"), None);
        // Tokens from before sign-ins were bound carry no session.
        let payload = URL_SAFE_NO_PAD.encode(
            json!({"p":ENTER,"s":"abcdefghijklmnop","u":user.user,"e":now() + 60}).to_string(),
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
        mac.update(payload.as_bytes());
        let unbound = format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        );
        assert_eq!(verify(&key, &unbound, ENTER, "abcdefghijklmnop"), None);
    }

    #[test]
    fn page_loads_renew_a_cookie_near_its_end() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, HeaderValue::from_static(value));
            }
            headers
        };
        let page = headers(&[("sec-fetch-dest", "iframe")]);
        let soon = now() + 600;
        assert!(renews(&Method::GET, &page, soon));
        assert!(renews(
            &Method::GET,
            &headers(&[("sec-fetch-dest", "document")]),
            soon
        ));
        assert!(renews(
            &Method::GET,
            &headers(&[("accept", "text/html,*/*")]),
            soon
        ));
        assert!(!renews(&Method::GET, &page, now() + VIEW_SECONDS));
        assert!(!renews(&Method::POST, &page, soon));
        assert!(!renews(
            &Method::GET,
            &headers(&[("sec-fetch-dest", "script")]),
            soon
        ));
        assert!(!renews(
            &Method::GET,
            &headers(&[("sec-fetch-dest", "empty"), ("accept", "text/html")]),
            soon
        ));
    }

    #[test]
    fn only_the_preview_itself_may_send_changes() {
        let origin = "https://abcdefghijklmnop.sbx.example.com";
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, HeaderValue::from_static(value));
            }
            headers
        };
        assert!(!cross_origin(
            &headers(&[("sec-fetch-site", "same-origin")]),
            origin
        ));
        assert!(!cross_origin(
            &headers(&[("origin", "https://abcdefghijklmnop.sbx.example.com")]),
            origin
        ));
        // Requests from no browser at all carry neither header.
        assert!(!cross_origin(&headers(&[]), origin));
        for refused in [
            headers(&[("sec-fetch-site", "same-site")]),
            headers(&[("sec-fetch-site", "cross-site")]),
            headers(&[
                ("sec-fetch-site", "same-site"),
                ("origin", "https://abcdefghijklmnop.sbx.example.com"),
            ]),
            headers(&[("origin", "https://bbcdefghijklmnop.sbx.example.com")]),
            headers(&[("origin", "null")]),
        ] {
            assert!(cross_origin(&refused, origin), "{refused:?}");
        }
    }

    #[test]
    fn preview_hosts_are_recognised_exactly() {
        let host = |h: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(h).unwrap());
            preview_slug(&headers, "sbx.example.com", "")
        };
        let suffixed = |h: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(h).unwrap());
            preview_slug(&headers, "sbx.example.com", "-dev")
        };
        // A second Chat on the same domain answers only its own suffix.
        assert_eq!(
            suffixed("abcdefghijklmnop-dev.sbx.example.com").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert_eq!(suffixed("abcdefghijklmnop.sbx.example.com"), None);
        assert_eq!(host("abcdefghijklmnop-dev.sbx.example.com"), None);
        assert_eq!(
            host("abcdefghijklmnop.sbx.example.com").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert_eq!(
            host("ABCDEFGHIJKLMNOP.sbx.example.com:443").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert_eq!(host("chat.example.com"), None);
        assert_eq!(host("a.b.sbx.example.com"), None);
        assert_eq!(host("abcdefghijklmnop.sbx.example.com.evil.test"), None);
    }

    #[test]
    fn chat_preview_cookie_is_not_forwarded() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static(
                "obleth_preview=secret; theme=dark; __Host-obleth_preview=other",
            ),
        );
        assert_eq!(upstream_cookies(&headers).as_deref(), Some("theme=dark"));
        assert_eq!(cookie(&headers, COOKIE).as_deref(), Some("secret"));
        assert_eq!(cookie(&headers, HOST_COOKIE).as_deref(), Some("other"));
    }

    /// The page `chunks` make once the console's tag is added.
    async fn with_tag(chunks: &[&[u8]]) -> String {
        let stream = futures_util::stream::iter(
            chunks
                .iter()
                .map(|c| Ok::<_, std::convert::Infallible>(axum::body::Bytes::copy_from_slice(c)))
                .collect::<Vec<_>>(),
        );
        let parts: Vec<_> = with_console(stream).collect().await;
        let bytes: Vec<u8> = parts
            .into_iter()
            .flat_map(|p| p.unwrap().to_vec())
            .collect();
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn the_console_goes_right_after_the_doctype() {
        let tag = std::str::from_utf8(CONSOLE_TAG).unwrap();
        assert_eq!(
            with_tag(&[b"<!doctype html><title>A</title>"]).await,
            format!("<!doctype html>{tag}<title>A</title>")
        );
        // Upper case, a byte order mark, whitespace and a comment before it.
        assert_eq!(
            with_tag(&[b"\xEF\xBB\xBF \n<!-- built --><!DOCTYPE HTML PUBLIC \"x\">\n<html>"]).await,
            format!("\u{feff} \n<!-- built --><!DOCTYPE HTML PUBLIC \"x\">{tag}\n<html>")
        );
        // Split across chunks, even inside the doctype and the mark.
        assert_eq!(
            with_tag(&[b"\xEF", b"\xBB\xBF<!DOC", b"TYPE ht", b"ml>", b"<p>hi</p>"]).await,
            format!("\u{feff}<!DOCTYPE html>{tag}<p>hi</p>")
        );
        // No doctype: at the start, before any content.
        assert_eq!(
            with_tag(&[b"<html><body>x"]).await,
            format!("{tag}<html><body>x")
        );
        assert_eq!(with_tag(&[b"  plain"]).await, format!("  {tag}plain"));
        assert_eq!(with_tag(&[b"<", b"p>x"]).await, format!("{tag}<p>x"));
        // A page that ends before anything else.
        assert_eq!(
            with_tag(&[b"<!doctype html>"]).await,
            format!("<!doctype html>{tag}")
        );
        assert_eq!(with_tag(&[]).await, "");
        // A doctype that never ends is left alone rather than put in quirks mode.
        let open = format!("<!doctype {}", "x".repeat(2000));
        assert_eq!(with_tag(&[open.as_bytes(), b">"]).await, format!("{open}>"));
        assert_eq!(with_tag(&[b"<!-- never ends"]).await, "<!-- never ends");
    }

    #[test]
    fn the_console_spot_waits_only_for_the_start_of_the_page() {
        assert_eq!(console_spot(b"", false), Spot::More);
        assert_eq!(console_spot(b"<!doc", false), Spot::More);
        assert_eq!(console_spot(b"<!--", false), Spot::More);
        assert_eq!(console_spot(b"<!doctype html", false), Spot::More);
        assert_eq!(console_spot(b"<!doctype html>", false), Spot::At(15));
        assert_eq!(console_spot(b"<div>", false), Spot::At(0));
        assert_eq!(console_spot(&[b' '; HEAD_SCAN], false), Spot::At(HEAD_SCAN));
        let mut long = b"<!doctype ".to_vec();
        long.resize(HEAD_SCAN, b'x');
        assert_eq!(console_spot(&long, false), Spot::Nowhere);
    }

    #[test]
    fn app_cookies_stay_on_their_own_host() {
        assert_eq!(
            app_cookie("sid=1; Domain=example.com; Path=/; HttpOnly").as_deref(),
            Some("sid=1; Path=/; HttpOnly")
        );
        assert_eq!(
            app_cookie("sid=1;domain = .example.com;Secure;DOMAIN").as_deref(),
            Some("sid=1; Secure")
        );
        assert_eq!(
            app_cookie("theme=dark; Max-Age=60").as_deref(),
            Some("theme=dark; Max-Age=60")
        );
        for chat in [
            "obleth_preview=forged; Path=/",
            "__Host-obleth_preview=forged; Path=/; Secure",
            "__Secure-obleth_chat=x; Secure",
            "__host-OBLETH_x=y",
        ] {
            assert_eq!(app_cookie(chat), None, "{chat}");
        }
    }
}
