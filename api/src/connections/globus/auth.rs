//! Connecting a person's Globus account: the authorization code flow with PKCE
//! against Globus Auth, with the app an administrator registered with Globus (a
//! confidential client: its id and secret). It is separate from signing in to Chat
//! and works whatever Chat's sign-in uses. The state a person carries to Globus is
//! bound to the sign-in that started it and used once.
//!
//! Each person's tokens are sealed in `connection_credentials` like a cluster token:
//! the Transfer token with its refresh token, and the Auth tokens Globus sends
//! beside it, kept only so Disconnect can revoke them. A Transfer access token is
//! refreshed when it expires, one replica at a time (the row is locked while Globus
//! answers). When Globus refuses the refresh token, the person is asked to connect
//! again.
use super::super::{audit, credential_aad, duplicate, Connections};
use super::{Failure, NAME, PAGE, URL};
use crate::audit::Action;
use crate::{auth::Identity, error::ApiError, AppState};
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, HeaderValue},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_util::StreamExt;
use openidconnect::PkceCodeChallenge;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

pub const TRANSFER_SCOPE: &str = "urn:globus:auth:scope:transfer.api.globus.org:all";
const TRANSFER_SERVER: &str = "transfer.api.globus.org";
const AUTH_SERVER: &str = "auth.globus.org";
/// Asked with the Transfer scope, so Chat can show who is connected, and for a
/// refresh token.
const IDENTITY_SCOPES: &str = "openid profile email offline_access";
/// How long a person has to come back from Globus.
const SIGN_IN_MINUTES: i64 = 10;
/// The most trips to Globus one person may have under way.
const SIGN_INS_OPEN: i64 = 10;
/// An access token is refreshed this many seconds before Globus says it expires.
const EARLY: i64 = 60;
const AUTH_TIMEOUT: Duration = Duration::from_secs(15);
/// Revocations asked of Globus at the same time.
const REVOKING: usize = 8;
/// How long disconnecting waits for Globus to take the tokens back. Someone may hold
/// hundreds, and the page gives up on an answer after 30 seconds.
const REVOKE_WAIT: Duration = Duration::from_secs(10);
/// The most Chat reads of one Globus Auth answer.
const AUTH_BODY: usize = 1024 * 1024;
/// Where a person lands after Globus when nothing else is asked.
const SETTINGS: &str = "/settings/mcp";

/// The app an administrator registered with Globus for this installation.
#[derive(Clone)]
pub struct App {
    pub connection: Uuid,
    pub client_id: String,
    secret: String,
    pub enabled: bool,
}
impl App {
    pub(in crate::connections) fn new(
        connection: Uuid,
        client_id: String,
        secret: String,
        enabled: bool,
    ) -> Self {
        Self {
            connection,
            client_id,
            secret,
            enabled,
        }
    }
    pub(super) fn secret(&self) -> &str {
        &self.secret
    }
}

/// A person's tokens, as sealed. Times are Unix seconds.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub(super) access: String,
    expires_at: i64,
    refresh: Option<String>,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    auth_access: Option<String>,
    #[serde(default)]
    auth_refresh: Option<String>,
    /// Tokens for single collections' files over HTTPS (files.rs), by collection id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, FileToken>,
}

/// A token that reads and writes files on one collection, and nothing else.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct FileToken {
    access: String,
    expires_at: i64,
    refresh: Option<String>,
}
impl FileToken {
    fn new(granted: Granted, refresh: Option<String>) -> Self {
        Self {
            access: granted.access,
            expires_at: chrono::Utc::now().timestamp() + granted.expires_in,
            refresh: granted.refresh.or(refresh),
        }
    }
}

impl Tokens {
    /// Usable for a while yet.
    pub(super) fn fresh(&self) -> bool {
        self.expires_at - EARLY > chrono::Utc::now().timestamp()
    }
    /// Every token held, for revoking them and for keeping them out of text.
    pub(super) fn secrets(&self) -> Vec<&str> {
        [
            Some(self.access.as_str()),
            self.refresh.as_deref(),
            self.auth_access.as_deref(),
            self.auth_refresh.as_deref(),
        ]
        .into_iter()
        .flatten()
        .chain(
            self.files
                .values()
                .flat_map(|f| [Some(f.access.as_str()), f.refresh.as_deref()])
                .flatten(),
        )
        .filter(|t| !t.is_empty())
        .collect()
    }
    /// These tokens without the ones `other` holds too, for revoking what is replaced or
    /// not kept: Globus may hand out one that is in use already.
    fn without(self, other: &Self) -> Self {
        let kept = other.secrets();
        let left = |token: Option<String>| token.filter(|t| !kept.contains(&t.as_str()));
        Self {
            access: left(Some(self.access)).unwrap_or_default(),
            refresh: left(self.refresh),
            auth_access: left(self.auth_access),
            auth_refresh: left(self.auth_refresh),
            files: self
                .files
                .into_iter()
                .map(|(collection, f)| {
                    let file = FileToken {
                        access: left(Some(f.access)).unwrap_or_default(),
                        refresh: left(f.refresh),
                        ..FileToken::default()
                    };
                    (collection, file)
                })
                .collect(),
            ..Self::default()
        }
    }
}

/// One token of a Globus token answer.
#[derive(Debug, PartialEq)]
pub(super) struct Granted {
    pub access: String,
    pub refresh: Option<String>,
    pub expires_in: i64,
    pub scope: String,
}

/// The token for `server` in a Globus token answer. With OpenID scopes asked too, the
/// top-level token is Globus Auth's and the Transfer token is in `other_tokens`;
/// without, it may be the top-level one. Each is found by its `resource_server`,
/// never by its place.
pub(super) fn granted(answer: &Value, server: &str) -> Option<Granted> {
    std::iter::once(answer)
        .chain(answer["other_tokens"].as_array().into_iter().flatten())
        .find(|t| t["resource_server"] == server)
        .and_then(|t| {
            Some(Granted {
                access: t["access_token"]
                    .as_str()
                    .filter(|a| !a.is_empty())?
                    .to_owned(),
                refresh: t["refresh_token"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned),
                // Lifetimes vary; never assumed.
                expires_in: t["expires_in"].as_i64().unwrap_or(0).clamp(0, 30 * 86_400),
                scope: t["scope"].as_str().unwrap_or("").to_owned(),
            })
        })
}

impl Connections {
    /// Where Globus Auth and the Transfer API are. Chat uses Globus's own addresses;
    /// only tests point these at a stand-in.
    pub fn globus_hosts(mut self, hosts: super::Hosts) -> Self {
        self.globus = hosts;
        self
    }

    /// The installation's Globus app, when an administrator has set one up.
    pub(crate) async fn globus_app(&self) -> Result<Option<App>, ApiError> {
        let row: Option<(Uuid, Value, Option<Vec<u8>>, bool)> = sqlx::query_as(
            "SELECT id, options, token, enabled FROM connections WHERE kind='globus'",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(id, options, token, enabled)| {
            Some(App {
                connection: id,
                client_id: options["clientId"].as_str()?.to_owned(),
                secret: self.unseal(id.as_bytes(), token.as_deref()?).or_else(|| {
                    tracing::warn!("the Globus app's secret could not be decrypted");
                    None
                })?,
                enabled,
            })
        }))
    }

    /// The person's Transfer tokens, refreshed when the access token has expired or
    /// is the one Globus just refused (`refused`). The row stays locked while Globus
    /// answers, so one refresh token is used once at a time across replicas.
    pub(super) async fn globus_tokens(
        &self,
        app: &App,
        user: Uuid,
        refused: Option<&str>,
    ) -> Result<Tokens, Failure> {
        let unavailable = || {
            Failure::Unavailable(
                "Chat could not read this person's Globus sign-in. Try again shortly.".into(),
            )
        };
        let mut tx = self.pool.begin().await.map_err(|_| unavailable())?;
        let row: Option<(Vec<u8>, Value)> = sqlx::query_as(
            "SELECT token, options FROM connection_credentials WHERE connection_id=$1 AND user_id=$2 FOR UPDATE",
        )
        .bind(app.connection)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        let Some((sealed, options)) = row else {
            return Err(Failure::NotConnected);
        };
        if options["reconnect"] == true {
            return Err(Failure::Reconnect);
        }
        let aad = credential_aad(app.connection, user);
        let Some(tokens) = self
            .unseal(&aad, &sealed)
            .and_then(|t| serde_json::from_str::<Tokens>(&t).ok())
        else {
            self.globus_reconnect(&mut tx, app.connection, user).await;
            let _ = tx.commit().await;
            return Err(Failure::Reconnect);
        };
        let stale = !tokens.fresh() || refused.is_some_and(|r| r == tokens.access);
        if !stale {
            let _ = tx.commit().await;
            return Ok(tokens);
        }
        let Some(refresh) = tokens.refresh.clone() else {
            self.globus_reconnect(&mut tx, app.connection, user).await;
            let _ = tx.commit().await;
            return Err(Failure::Reconnect);
        };
        let answer = self
            .globus_token_request(
                app,
                &[("grant_type", "refresh_token"), ("refresh_token", &refresh)],
            )
            .await;
        match answer {
            Ok((200, answer)) => {
                let Some(new) = granted(&answer, TRANSFER_SERVER) else {
                    return Err(Failure::Unavailable(
                        "Globus did not send a Transfer token. Try again shortly.".into(),
                    ));
                };
                let tokens = Tokens {
                    access: new.access,
                    expires_at: chrono::Utc::now().timestamp() + new.expires_in,
                    // Kept unless Globus rotated it.
                    refresh: new.refresh.or(Some(refresh)),
                    scope: if new.scope.is_empty() {
                        tokens.scope
                    } else {
                        new.scope
                    },
                    auth_access: tokens.auth_access,
                    auth_refresh: tokens.auth_refresh,
                    files: tokens.files,
                };
                let saved = serde_json::to_string(&tokens).unwrap_or_default();
                sqlx::query("UPDATE connection_credentials SET token=$3, updated_at=NOW() WHERE connection_id=$1 AND user_id=$2")
                    .bind(app.connection)
                    .bind(user)
                    .bind(self.seal(&aad, &saved))
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| unavailable())?;
                tx.commit().await.map_err(|_| unavailable())?;
                Ok(tokens)
            }
            Ok((_, answer)) if answer["error"] == "invalid_grant" => {
                self.globus_reconnect(&mut tx, app.connection, user).await;
                let _ = tx.commit().await;
                Err(Failure::Reconnect)
            }
            Ok((_, answer))
                if matches!(
                    answer["error"].as_str(),
                    Some("invalid_client" | "unauthorized_client")
                ) =>
            {
                tracing::error!("Globus refused this installation's Globus app; check its client id and secret under {PAGE}");
                Err(Failure::Unavailable("Globus did not accept this server's Globus app. An administrator needs to check its client id and secret.".into()))
            }
            Ok((status, _)) => Err(Failure::Unavailable(format!(
                "Globus could not renew this person's sign-in (HTTP {status}). Try again shortly."
            ))),
            Err(()) => Err(Failure::Unavailable(
                "Globus could not be reached. Try again shortly.".into(),
            )),
        }
    }

    /// The person's token for one collection's files, renewed when it has expired or is
    /// the one the collection just refused. None when they have not consented to it, or
    /// no longer: then they are asked. The row stays locked, as for the Transfer token.
    pub(super) async fn globus_file_token(
        &self,
        app: &App,
        user: Uuid,
        collection: &str,
        refused: Option<&str>,
    ) -> Result<Option<String>, Failure> {
        let unavailable = || {
            Failure::Unavailable(
                "Chat could not read this person's Globus sign-in. Try again shortly.".into(),
            )
        };
        let mut tx = self.pool.begin().await.map_err(|_| unavailable())?;
        let sealed: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT token FROM connection_credentials WHERE connection_id=$1 AND user_id=$2 FOR UPDATE",
        )
        .bind(app.connection)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        let Some(sealed) = sealed else {
            return Err(Failure::NotConnected);
        };
        let aad = credential_aad(app.connection, user);
        let Some(mut tokens) = self
            .unseal(&aad, &sealed)
            .and_then(|t| serde_json::from_str::<Tokens>(&t).ok())
        else {
            return Err(Failure::Reconnect);
        };
        let Some(held) = tokens.files.get(collection).cloned() else {
            return Ok(None);
        };
        if held.expires_at - EARLY > chrono::Utc::now().timestamp()
            && refused != Some(held.access.as_str())
        {
            return Ok(Some(held.access));
        }
        let answer = match &held.refresh {
            Some(refresh) => {
                self.globus_token_request(
                    app,
                    &[("grant_type", "refresh_token"), ("refresh_token", refresh)],
                )
                .await
            }
            None => Ok((400, json!({"error": "invalid_grant"}))),
        };
        let renewed = match answer {
            Ok((200, answer)) => Some(
                granted(&answer, collection)
                    .map(|new| FileToken::new(new, held.refresh))
                    .ok_or_else(|| {
                        Failure::Unavailable(
                            "Globus did not renew access to this collection. Try again shortly."
                                .into(),
                        )
                    })?,
            ),
            Ok((_, answer)) if answer["error"] == "invalid_grant" => None,
            _ => {
                return Err(Failure::Unavailable(
                    "Globus could not renew access to this collection. Try again shortly.".into(),
                ))
            }
        };
        let access = renewed.as_ref().map(|t| t.access.clone());
        match renewed {
            Some(token) => tokens.files.insert(collection.to_owned(), token),
            None => tokens.files.remove(collection),
        };
        sqlx::query("UPDATE connection_credentials SET token=$3, updated_at=NOW() WHERE connection_id=$1 AND user_id=$2")
            .bind(app.connection)
            .bind(user)
            .bind(self.seal(&aad, &serde_json::to_string(&tokens).unwrap_or_default()))
            .execute(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
        tx.commit().await.map_err(|_| unavailable())?;
        Ok(access)
    }

    /// Marks a person's Globus sign-in as ended: their tokens are dropped and they are
    /// asked to connect again. Who they were stays, to show beside Connect again.
    async fn globus_reconnect(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        connection: Uuid,
        user: Uuid,
    ) {
        let emptied = self.seal(&credential_aad(connection, user), "null");
        if let Err(error) = sqlx::query("UPDATE connection_credentials SET token=$3, options=options || '{\"reconnect\":true}'::jsonb, updated_at=NOW() WHERE connection_id=$1 AND user_id=$2")
            .bind(connection)
            .bind(user)
            .bind(emptied)
            .execute(&mut **tx)
            .await
        {
            tracing::warn!("could not mark a Globus sign-in as ended: {error}");
        }
    }

    /// A request to Globus Auth's token endpoint as the app (HTTP Basic, as Globus's
    /// own SDK sends it): its status and answer, or nothing when none came back.
    async fn globus_token_request(
        &self,
        app: &App,
        form: &[(&str, &str)],
    ) -> Result<(u16, Value), ()> {
        self.globus_token_request_as(&app.client_id, &app.secret, form)
            .await
    }

    /// Whether Globus takes an app's client id and secret: a client-credentials grant
    /// at the token endpoint, whose token is revoked again at once.
    async fn globus_check_app(&self, client_id: &str, secret: &str) -> AppCheck {
        let answer = self
            .globus_token_request_as(
                client_id,
                secret,
                &[
                    ("grant_type", "client_credentials"),
                    ("scope", TRANSFER_SCOPE),
                ],
            )
            .await;
        let check = app_check(&answer);
        if let (AppCheck::Accepted, Ok((_, body))) = (check, &answer) {
            if let (Ok(url), Some(token)) = (
                self.globus.auth.join("v2/oauth2/token/revoke"),
                body["access_token"].as_str(),
            ) {
                let _ = self
                    .clients
                    .any
                    .post(url)
                    .basic_auth(client_id, Some(secret))
                    .form(&[("token", token)])
                    .timeout(AUTH_TIMEOUT)
                    .send()
                    .await;
            }
        }
        check
    }

    async fn globus_token_request_as(
        &self,
        client_id: &str,
        secret: &str,
        form: &[(&str, &str)],
    ) -> Result<(u16, Value), ()> {
        let url = self.globus.auth.join("v2/oauth2/token").map_err(|_| ())?;
        let response = self
            .clients
            .any
            .post(url)
            .basic_auth(client_id, Some(secret))
            .form(form)
            .timeout(AUTH_TIMEOUT)
            .send()
            .await
            .map_err(|_| ())?;
        let status = response.status().as_u16();
        let body = crate::http::read_capped(response, AUTH_BODY)
            .await
            .map_err(|_| ())?;
        Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }

    /// Revokes every token held at Globus, a few at a time: someone may hold two for each
    /// of many collections. True when Globus took each one.
    pub(super) async fn globus_revoke(&self, app: &App, tokens: &Tokens) -> bool {
        let Ok(url) = self.globus.auth.join("v2/oauth2/token/revoke") else {
            return false;
        };
        // Refresh tokens first: they are what lasts.
        let order = [
            tokens.refresh.as_deref(),
            tokens.auth_refresh.as_deref(),
            Some(tokens.access.as_str()),
            tokens.auth_access.as_deref(),
        ];
        let mut order = order.to_vec();
        for file in tokens.files.values() {
            order.push(file.refresh.as_deref());
            order.push(Some(file.access.as_str()));
        }
        let requests: Vec<_> = order
            .into_iter()
            .flatten()
            .filter(|t| !t.is_empty())
            .map(|token| {
                self.clients
                    .any
                    .post(url.clone())
                    .basic_auth(&app.client_id, Some(&app.secret))
                    .form(&[("token", token)])
                    .timeout(AUTH_TIMEOUT)
                    .send()
            })
            .collect();
        futures_util::stream::iter(requests)
            .buffer_unordered(REVOKING)
            .fold(true, |all, answer| async move {
                all && matches!(answer, Ok(answer) if answer.status().is_success())
            })
            .await
    }

    /// Revokes, in the background, tokens nobody needs any more.
    fn globus_revoke_soon(&self, app: App, tokens: Tokens) {
        if tokens.secrets().is_empty() {
            return;
        }
        let connections = self.clone();
        tokio::spawn(async move {
            connections.globus_revoke(&app, &tokens).await;
        });
    }

    /// Who the person is at Globus, from Globus Auth's userinfo.
    async fn globus_identity(&self, access: &str) -> Value {
        let Ok(url) = self.globus.auth.join("v2/oauth2/userinfo") else {
            return Value::Null;
        };
        let Ok(response) = self
            .clients
            .any
            .get(url)
            .bearer_auth(access)
            .timeout(AUTH_TIMEOUT)
            .send()
            .await
        else {
            return Value::Null;
        };
        if !response.status().is_success() {
            return Value::Null;
        }
        match crate::http::read_capped(response, AUTH_BODY).await {
            Ok(body) => serde_json::from_slice(&body).unwrap_or(Value::Null),
            Err(_) => Value::Null,
        }
    }

    /// A person's tokens as sealed, when they can be read.
    async fn globus_saved(&self, connection: Uuid, user: Uuid) -> Option<Tokens> {
        let sealed: Vec<u8> = sqlx::query_scalar(
            "SELECT token FROM connection_credentials WHERE connection_id=$1 AND user_id=$2",
        )
        .bind(connection)
        .bind(user)
        .fetch_optional(&self.pool)
        .await
        .ok()??;
        self.globus_opened(connection, user, &sealed)
    }

    fn globus_opened(&self, connection: Uuid, user: Uuid, sealed: &[u8]) -> Option<Tokens> {
        self.unseal(&credential_aad(connection, user), sealed)
            .and_then(|t| serde_json::from_str(&t).ok())
    }

    /// Revokes, in the background, the tokens everyone connected to the app holds: the
    /// app is going away, or changing.
    async fn globus_revoke_everyone(&self, app: &App) {
        let users: Vec<Uuid> =
            sqlx::query_scalar("SELECT user_id FROM connection_credentials WHERE connection_id=$1")
                .bind(app.connection)
                .fetch_all(&self.pool)
                .await
                .unwrap_or_default();
        let mut held = vec![];
        for user in users {
            if let Some(tokens) = self.globus_saved(app.connection, user).await {
                held.push(tokens);
            }
        }
        if held.is_empty() {
            return;
        }
        let (connections, app) = (self.clone(), app.clone());
        tokio::spawn(async move {
            for tokens in held {
                connections.globus_revoke(&app, &tokens).await;
            }
        });
    }
}

fn connections(s: &AppState) -> Result<Connections, ApiError> {
    s.connections
        .clone()
        .ok_or_else(|| ApiError::feature_off("Connections are not configured"))
}

/// Where Globus sends people back: this address must be registered with the app.
pub fn redirect_uri(origin: &str) -> String {
    format!("{}/api/globus/callback", origin.trim_end_matches('/'))
}

/// Globus takes an https redirect address, or http only for localhost.
fn redirect_allowed(origin: &str) -> bool {
    url::Url::parse(origin).is_ok_and(|u| {
        u.scheme() == "https"
            || (u.scheme() == "http"
                && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/globus", get(overview))
        .route("/api/globus/app", put(save_app).delete(remove_app))
        .route("/api/globus/connect", post(connect))
        .route("/api/globus/callback", get(callback))
        .route("/api/globus/account", delete(disconnect))
        .route(
            "/api/globus/transfers",
            get(super::files::started).post(super::files::start),
        )
        .route("/api/globus/transfers/{id}", get(super::transfer_card))
        .route("/api/globus/collections", get(super::files::collections))
        .route(
            "/api/globus/collections/{id}/folder",
            get(super::files::open).post(super::files::create),
        )
}

/// Globus as the person sees it: whether it is set up, whether they are connected
/// and as whom. An administrator also sees the app and the address to register.
async fn overview(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let connections = connections(&s)?;
    Ok(Json(view(&s, &connections, &user).await?))
}

async fn view(
    s: &AppState,
    connections: &Connections,
    user: &crate::auth::Identity,
) -> Result<Value, ApiError> {
    let admin = user.is_admin();
    let app = connections.globus_app().await?;
    let mut answer = match &app {
        Some(app) if app.enabled || admin => {
            let credential: Option<Value> = sqlx::query_scalar(
                "SELECT options FROM connection_credentials WHERE connection_id=$1 AND user_id=$2",
            )
            .bind(app.connection)
            .bind(user.id)
            .fetch_optional(&connections.pool)
            .await?;
            let opted_out: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM connection_opt_outs WHERE user_id=$1 AND connection_id=$2)")
                .bind(user.id)
                .bind(app.connection)
                .fetch_one(&connections.pool)
                .await?;
            let account = match &credential {
                None => json!({"state": "none"}),
                Some(options) => json!({
                    "state": if options["reconnect"] == true { "reconnect" } else { "connected" },
                    "identity": options["identity"],
                    "name": options["name"],
                }),
            };
            json!({"configured": true, "connectionId": app.connection, "enabled": app.enabled, "optedOut": opted_out, "account": account})
        }
        _ => json!({"configured": false}),
    };
    if admin {
        let origin = s.auth.origin();
        answer["redirectUri"] = json!(redirect_uri(origin));
        answer["redirectAllowed"] = json!(redirect_allowed(origin));
        if let Some(app) = &app {
            answer["clientId"] = json!(app.client_id);
            answer["hasSecret"] = json!(true);
            let people: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM connection_credentials WHERE connection_id=$1",
            )
            .bind(app.connection)
            .fetch_one(&connections.pool)
            .await?;
            answer["people"] = json!(people);
        }
    }
    Ok(answer)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppInput {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
}

/// What Globus said to the app's client id and secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppCheck {
    Accepted,
    /// Globus refused them: 401, or a 400 or 403 that names the client. The status
    /// for a wrong secret is not documented, and a 400 can also be about the grant
    /// or the scope, which says nothing of the secret.
    Refused,
    /// Globus could not be reached, or its answer does not say.
    Unchecked,
}

/// What a client-credentials grant's answer says of the app's id and secret.
pub fn app_check(answer: &Result<(u16, Value), ()>) -> AppCheck {
    match answer {
        Ok((200..=299, _)) => AppCheck::Accepted,
        Ok((401, _)) => AppCheck::Refused,
        Ok((400 | 403, body))
            if matches!(
                body["error"].as_str(),
                Some("invalid_client" | "unauthorized_client")
            ) =>
        {
            AppCheck::Refused
        }
        _ => AppCheck::Unchecked,
    }
}

/// Sets up Globus, or changes its app, once Globus has taken the client id and
/// secret; when Globus cannot be reached they are saved and the answer says they
/// were not checked. A new client id ends everyone's Globus sign-ins: their tokens
/// belong to the old app, so they connect again.
async fn save_app(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AppInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require_admin(&headers, true).await?;
    let connections = connections(&s)?;
    let client_id = Uuid::parse_str(body.client_id.trim())
        .map_err(|_| ApiError::bad("The client id is the UUID Globus shows for the app"))?
        .to_string();
    let secret = match body.client_secret.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(secret)
            if secret.len() <= 512 && secret.bytes().all(|b| (0x21..=0x7e).contains(&b)) =>
        {
            Some(secret.to_owned())
        }
        Some(_) => {
            return Err(ApiError::bad(
                "The client secret is one line of printable characters",
            ))
        }
    };
    let tools = Value::Array(
        super::tools()
            .iter()
            .map(super::super::mcp::Tool::to_json)
            .collect(),
    );
    let existing = connections.globus_app().await?;
    let tried = match (&secret, &existing) {
        (Some(secret), _) => secret.clone(),
        (None, Some(app)) => app.secret.clone(),
        (None, None) => return Err(ApiError::bad("Enter the app's client secret")),
    };
    let check = connections.globus_check_app(&client_id, &tried).await;
    if check == AppCheck::Refused {
        return Err(ApiError::bad(
            "Globus did not accept this client ID and secret. Check both at app.globus.org and enter them again.",
        ));
    }
    match existing {
        None => {
            let secret = secret.ok_or_else(|| ApiError::bad("Enter the app's client secret"))?;
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO connections(id,owner_id,name,url,token,confirm_actions,tools,server_name,checked_at,kind,options) VALUES($1,NULL,$2,$3,$4,TRUE,$5,$2,NOW(),'globus',$6)")
                .bind(id)
                .bind(NAME)
                .bind(URL)
                .bind(connections.seal(id.as_bytes(), &secret))
                .bind(&tools)
                .bind(json!({"clientId": client_id}))
                .execute(&connections.pool)
                .await
                .map_err(|error| match &error {
                    sqlx::Error::Database(e) if e.code().as_deref() == Some("23505") => ApiError::conflict(
                        "A shared connection is already named Globus. Rename it, then set up Globus.",
                    ),
                    _ => duplicate(error),
                })?;
            audit(
                &connections.pool,
                user.id,
                Action::CONNECTION_CREATE,
                id,
                NAME,
                URL,
            )
            .await;
        }
        Some(app) => {
            let changed = app.client_id != client_id;
            // The new app is saved first: a sign-in finishing meanwhile either saved
            // before this (and is revoked below) or sees the new app and saves nothing.
            let sealed = secret
                .as_deref()
                .map(|secret| connections.seal(app.connection.as_bytes(), secret));
            sqlx::query("UPDATE connections SET options=$2, token=COALESCE($3, token), tools=$4, updated_at=NOW() WHERE id=$1")
                .bind(app.connection)
                .bind(json!({"clientId": client_id}))
                .bind(sealed)
                .bind(&tools)
                .execute(&connections.pool)
                .await?;
            if changed {
                connections.globus_revoke_everyone(&app).await;
                let users: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT user_id FROM connection_credentials WHERE connection_id=$1",
                )
                .bind(app.connection)
                .fetch_all(&connections.pool)
                .await?;
                let mut tx = connections.pool.begin().await?;
                for person in users {
                    connections
                        .globus_reconnect(&mut tx, app.connection, person)
                        .await;
                }
                tx.commit().await?;
            }
            audit(
                &connections.pool,
                user.id,
                Action::CONNECTION_UPDATE,
                app.connection,
                NAME,
                URL,
            )
            .await;
        }
    }
    let mut answer = view(&s, &connections, &user).await?;
    answer["checked"] = json!(check == AppCheck::Accepted);
    Ok(Json(answer))
}

/// Takes Globus off the server. Everyone's tokens are revoked at Globus in the
/// background, and the transfers chats recorded go with it.
async fn remove_app(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require_admin(&headers, true).await?;
    let connections = connections(&s)?;
    if let Some(app) = connections.globus_app().await? {
        remove(&connections, &app, user.id).await?;
    }
    Ok(Json(view(&s, &connections, &user).await?))
}

/// Removes the Globus connection, revoking everyone's tokens first.
pub(in crate::connections) async fn remove(
    connections: &Connections,
    app: &App,
    actor: Uuid,
) -> Result<(), ApiError> {
    connections.globus_revoke_everyone(app).await;
    sqlx::query("DELETE FROM connections WHERE id=$1")
        .bind(app.connection)
        .execute(&connections.pool)
        .await?;
    audit(
        &connections.pool,
        actor,
        Action::CONNECTION_DELETE,
        app.connection,
        NAME,
        URL,
    )
    .await;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConnectInput {
    /// The scopes Globus asked for, for consent to a collection.
    #[serde(default)]
    scopes: Vec<String>,
    /// What Globus asked of the sign-in: a fresh one, a particular identity.
    #[serde(default)]
    parameters: serde_json::Map<String, Value>,
    /// Where to come back to: a page of this site.
    next: Option<String>,
}

/// A path on this site to come back to, or Settings.
fn back_to(next: Option<&str>) -> String {
    match next {
        Some(next)
            if next.starts_with('/')
                && !next.starts_with("//")
                && !next.contains('\\')
                && next.len() <= 512
                && !next.chars().any(char::is_control)
                && !next.starts_with("/api/") =>
        {
            next.to_owned()
        }
        _ => SETTINGS.to_owned(),
    }
}

/// A Transfer scope Globus may ask for: the Transfer API's, alone or with the data
/// access of collections, such as
/// `…:all[*https://auth.globus.org/scopes/<collection>/data_access]`.
fn transfer_scope(scope: &str) -> bool {
    if scope == TRANSFER_SCOPE {
        return true;
    }
    let Some(inner) = scope
        .strip_prefix(TRANSFER_SCOPE)
        .and_then(|rest| rest.strip_prefix('['))
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    scope.len() <= 4096
        && !inner.trim().is_empty()
        && inner.split(' ').filter(|p| !p.is_empty()).all(|part| {
            part.trim_start_matches('*')
                .strip_prefix("https://auth.globus.org/scopes/")
                .and_then(|rest| rest.strip_suffix("/data_access"))
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        })
}

/// A scope for one collection's own files, as Chat asks consent for them (files.rs):
/// `https://auth.globus.org/scopes/<collection>/https`, and beside it the same
/// collection's `data_access`.
fn file_scope(scope: &str) -> Option<String> {
    let (collection, right) = scope
        .strip_prefix("https://auth.globus.org/scopes/")?
        .split_once('/')?;
    let collection = Uuid::parse_str(collection).ok()?.to_string();
    matches!(right, "https" | "data_access").then_some(collection)
}

/// The scopes a trip to Globus asks for: who the person is, a refresh token, and the
/// Transfer scope, with any collection's data access Globus asked consent for, and
/// the files of any collection Chat asks consent for.
fn scopes_for(
    asked: &[String],
    parameters: &serde_json::Map<String, Value>,
) -> Result<String, ApiError> {
    let mut transfer: Vec<String> = asked
        .iter()
        .cloned()
        .chain(
            parameters
                .get("required_scopes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        )
        .collect();
    transfer.dedup();
    let files: Vec<String> = transfer
        .extract_if(.., |s| file_scope(s).is_some())
        .collect();
    if transfer.len() + files.len() > 10 || !transfer.iter().all(|s| transfer_scope(s)) {
        return Err(ApiError::bad("Those are not scopes Chat asks Globus for"));
    }
    if transfer.is_empty() {
        transfer.push(TRANSFER_SCOPE.into());
    }
    transfer.extend(files);
    Ok(format!("{IDENTITY_SCOPES} {}", transfer.join(" ")))
}

/// What Globus asked of the sign-in, as the authorize address takes it. Only the
/// parameters Globus documents are passed on, each checked for its form; lists go
/// comma separated.
fn authorization_query(
    parameters: &serde_json::Map<String, Value>,
) -> Result<Vec<(&'static str, String)>, ApiError> {
    let bad = || ApiError::bad("Globus asked for a sign-in Chat cannot pass on");
    let list = |value: &Value| -> Result<String, ApiError> {
        let items: Vec<String> = match value {
            Value::String(text) => text.split(',').map(|s| s.trim().to_owned()).collect(),
            Value::Array(items) => items
                .iter()
                .map(|i| i.as_str().map(|s| s.trim().to_owned()).ok_or_else(bad))
                .collect::<Result<_, _>>()?,
            _ => return Err(bad()),
        };
        let fine = !items.is_empty()
            && items.len() <= 20
            && items.iter().all(|i| {
                !i.is_empty()
                    && i.len() <= 256
                    && i.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "@._:-".contains(c))
            });
        fine.then(|| items.join(",")).ok_or_else(bad)
    };
    let mut query = vec![];
    for (key, value) in parameters {
        match key.as_str() {
            "session_message" => {
                let text: String = value
                    .as_str()
                    .ok_or_else(bad)?
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(1000)
                    .collect();
                query.push(("session_message", text));
            }
            "session_required_identities" => {
                query.push(("session_required_identities", list(value)?))
            }
            "session_required_policies" => query.push(("session_required_policies", list(value)?)),
            "session_required_single_domain" => {
                query.push(("session_required_single_domain", list(value)?))
            }
            "session_required_mfa" if value == &Value::Bool(true) || value == "true" => {
                query.push(("session_required_mfa", "true".into()))
            }
            "prompt" if value == "login" => query.push(("prompt", "login".into())),
            // Read with the scopes; anything else Globus may add is not passed on.
            _ => {}
        }
    }
    Ok(query)
}

fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// Starts a trip to Globus: for connecting, connecting again, consent to a
/// collection, or the sign-in Globus asked for. Answers the address to open.
async fn connect(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ConnectInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let session = user.session.ok_or_else(ApiError::unauthorized)?;
    let connections = connections(&s)?;
    let app = connections
        .globus_app()
        .await?
        .filter(|a| a.enabled)
        .ok_or_else(|| ApiError::feature_off("Globus is not set up on this server"))?;
    let scopes = scopes_for(&body.scopes, &body.parameters)?;
    let extra = authorization_query(&body.parameters)?;
    sqlx::query("DELETE FROM globus_sign_ins WHERE owner_id=$1 AND expires_at <= NOW()")
        .bind(user.id)
        .execute(&connections.pool)
        .await?;
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM globus_sign_ins WHERE owner_id=$1")
        .bind(user.id)
        .fetch_one(&connections.pool)
        .await?;
    if open >= SIGN_INS_OPEN {
        return Err(ApiError::too_many(
            "Too many trips to Globus at once. Wait a few minutes and try again.",
        ));
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let state = URL_SAFE_NO_PAD.encode(bytes);
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    sqlx::query("INSERT INTO globus_sign_ins(state_hash,owner_id,session_id,connection_id,pkce_verifier,scopes,return_to,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,NOW() + make_interval(mins => $8))")
        .bind(digest(&state))
        .bind(user.id)
        .bind(session)
        .bind(app.connection)
        .bind(verifier.secret())
        .bind(&scopes)
        .bind(back_to(body.next.as_deref()))
        .bind(SIGN_IN_MINUTES as i32)
        .execute(&connections.pool)
        .await?;
    let mut url = connections
        .globus
        .auth
        .join("v2/oauth2/authorize")
        .map_err(|_| ApiError::internal())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("client_id", &app.client_id)
            .append_pair("redirect_uri", &redirect_uri(s.auth.origin()))
            .append_pair("scope", &scopes)
            .append_pair("state", &state)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", challenge.as_str())
            .append_pair("code_challenge_method", "S256");
        for (key, value) in &extra {
            pairs.append_pair(key, value);
        }
    }
    Ok(Json(json!({"url": url.as_str()})))
}

#[derive(Deserialize)]
struct CallbackInput {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(sqlx::FromRow)]
struct SignIn {
    connection_id: Uuid,
    pkce_verifier: String,
    return_to: Option<String>,
}

/// The person is back from Globus. The state must be one this sign-in started and
/// has not used; then the code is traded for tokens, which are sealed. Either way
/// the person goes back to where they started, told how it went.
async fn callback(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(input): Query<CallbackInput>,
) -> Response {
    let (to, outcome) = finish(&s, &headers, input).await;
    let separator = if to.contains('?') { '&' } else { '?' };
    let mut response = Redirect::to(&format!("{to}{separator}globus={outcome}")).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

async fn finish(s: &AppState, headers: &HeaderMap, input: CallbackInput) -> (String, &'static str) {
    let settings = SETTINGS.to_owned();
    let Ok(user) = s.auth.require(headers, false).await else {
        return (settings, "expired");
    };
    let (Some(connections), Some(session), Some(state)) = (
        s.connections.clone(),
        user.session,
        input.state.filter(|st| st.len() <= 1024),
    ) else {
        return (settings, "expired");
    };
    // Taking the row uses the state up: only the sign-in that started this trip, as
    // the same person, gets to trade its code, once. The row stays, taken, until the
    // tokens are saved: a disconnect meanwhile deletes it.
    let taken: Option<SignIn> = sqlx::query_as("UPDATE globus_sign_ins SET taken_at=NOW() WHERE state_hash=$1 AND owner_id=$2 AND session_id=$3 AND expires_at > NOW() AND taken_at IS NULL RETURNING connection_id, pkce_verifier, return_to")
        .bind(digest(&state))
        .bind(user.id)
        .bind(session)
        .fetch_optional(&connections.pool)
        .await
        .ok()
        .flatten();
    let Some(taken) = taken else {
        tracing::info!("a Globus sign-in came back with a state this sign-in did not start");
        return (settings, "expired");
    };
    let to = back_to(taken.return_to.as_deref());
    let outcome = trade(
        s,
        &connections,
        &user,
        &state,
        taken,
        input.code,
        input.error,
    )
    .await;
    let _ = sqlx::query("DELETE FROM globus_sign_ins WHERE state_hash=$1")
        .bind(digest(&state))
        .execute(&connections.pool)
        .await;
    (to, outcome)
}

/// Trades a taken sign-in's code for tokens and saves them, if the sign-in and the
/// app are still the ones the trip started with.
async fn trade(
    s: &AppState,
    connections: &Connections,
    user: &Identity,
    state: &str,
    taken: SignIn,
    code: Option<String>,
    error: Option<String>,
) -> &'static str {
    if error.is_some() {
        return "cancelled";
    }
    let Some(code) = code.filter(|c| !c.is_empty() && c.len() <= 4096) else {
        return "failed";
    };
    let Ok(Some(app)) = connections.globus_app().await else {
        return "failed";
    };
    if app.connection != taken.connection_id || !app.enabled {
        return "failed";
    }
    let redirect = redirect_uri(s.auth.origin());
    let answer = connections
        .globus_token_request(
            &app,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("code_verifier", &taken.pkce_verifier),
            ],
        )
        .await;
    let answer = match answer {
        Ok((200, answer)) => answer,
        Ok((status, answer)) => {
            tracing::warn!(
                status,
                error = answer["error"].as_str().unwrap_or(""),
                "Globus did not trade a sign-in code for tokens"
            );
            return "failed";
        }
        Err(()) => {
            tracing::warn!("Globus could not be reached to trade a sign-in code");
            return "failed";
        }
    };
    let Some(transfer) = granted(&answer, TRANSFER_SERVER) else {
        tracing::warn!("Globus's answer to a sign-in carried no Transfer token");
        return "failed";
    };
    let auth = granted(&answer, AUTH_SERVER);
    let who = match &auth {
        Some(auth) => connections.globus_identity(&auth.access).await,
        None => Value::Null,
    };
    let text = |key: &str| {
        who[key].as_str().map(|v| {
            v.chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>()
        })
    };
    // Access to single collections' files that Globus granted with this trip. Its answer
    // names each by the collection's id.
    let mut files: BTreeMap<String, FileToken> = answer["other_tokens"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| Uuid::parse_str(t["resource_server"].as_str()?).ok())
        .map(|id| id.to_string())
        .filter_map(|id| Some((id.clone(), FileToken::new(granted(&answer, &id)?, None))))
        .collect();
    // What the same person granted before still holds; a trip asks only for what is new.
    let before = connections.globus_saved(app.connection, user.id).await;
    if let (Some(before), Some(sub)) = (&before, text("sub")) {
        let was: Option<String> = sqlx::query_scalar("SELECT options->>'sub' FROM connection_credentials WHERE connection_id=$1 AND user_id=$2")
            .bind(app.connection)
            .bind(user.id)
            .fetch_optional(&connections.pool)
            .await
            .ok()
            .flatten()
            .flatten();
        if was.as_deref() == Some(sub.as_str()) {
            for (collection, token) in &before.files {
                files
                    .entry(collection.clone())
                    .or_insert_with(|| token.clone());
            }
        }
    }
    let tokens = Tokens {
        access: transfer.access,
        expires_at: chrono::Utc::now().timestamp() + transfer.expires_in,
        refresh: transfer.refresh,
        scope: transfer.scope,
        auth_access: auth.as_ref().map(|a| a.access.clone()),
        auth_refresh: auth.and_then(|a| a.refresh),
        files,
    };
    let saved = serde_json::to_string(&tokens).unwrap_or_default();
    let sealed = connections.seal(&credential_aad(app.connection, user.id), &saved);
    let options = json!({
        "identity": text("preferred_username").or_else(|| text("email")),
        "name": text("name"),
        "sub": text("sub"),
    });
    // What this trip brought, without what the person held before: that stays in use when
    // the new tokens are not kept.
    let new = |tokens: Tokens| match &before {
        Some(before) => tokens.without(before),
        None => tokens,
    };
    match save(connections, &app, user.id, state, sealed, &options).await {
        Ok(true) => {}
        Ok(false) => {
            // Disconnected, or the app changed, while Globus answered: these tokens
            // are not kept, so they are revoked.
            tracing::info!(
                "a Globus sign-in ended while its code was traded; its tokens are revoked"
            );
            connections.globus_revoke_soon(app, new(tokens));
            return "failed";
        }
        Err(error) => {
            tracing::warn!("could not save a Globus sign-in: {error}");
            if not_saved(connections, state).await {
                connections.globus_revoke_soon(app, new(tokens));
            }
            return "failed";
        }
    }
    // The tokens this trip replaced are of no more use: revoke the ones Globus did not
    // hand back again.
    if let Some(before) = before {
        connections.globus_revoke_soon(app, before.without(&tokens));
    }
    "connected"
}

/// Whether a save that failed is known to have kept nothing. An error on commit leaves
/// that open, but a save deletes its sign-in row in the same transaction: with the row
/// still there once its lock is free, the tokens were not saved.
async fn not_saved(connections: &Connections, state: &str) -> bool {
    let look = async {
        let mut tx = connections.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT 1 FROM globus_sign_ins WHERE state_hash=$1 FOR UPDATE")
            .bind(digest(state))
            .fetch_optional(&mut *tx)
            .await
    };
    matches!(look.await, Ok(Some(_)))
}

/// Saves a sign-in's tokens in one transaction with the checks that its sign-in row is
/// still there (a disconnect deletes it) and the app is still the one that issued
/// them. The app row is held until commit, so a change of app waits for the save and
/// then finds the new tokens to revoke.
async fn save(
    connections: &Connections,
    app: &App,
    user: Uuid,
    state: &str,
    sealed: Vec<u8>,
    options: &Value,
) -> Result<bool, sqlx::Error> {
    let mut tx = connections.pool.begin().await?;
    let same_app: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM connections WHERE id=$1 AND kind='globus' AND enabled AND options->>'clientId'=$2 FOR SHARE)")
        .bind(app.connection)
        .bind(&app.client_id)
        .fetch_one(&mut *tx)
        .await?;
    let still: bool = sqlx::query_scalar("WITH gone AS (DELETE FROM globus_sign_ins WHERE state_hash=$1 AND owner_id=$2 AND taken_at IS NOT NULL RETURNING 1) SELECT EXISTS(SELECT 1 FROM gone)")
        .bind(digest(state))
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
    if !(same_app && still) {
        return Ok(false);
    }
    sqlx::query("INSERT INTO connection_credentials(connection_id,user_id,token,options) VALUES($1,$2,$3,$4) ON CONFLICT (connection_id,user_id) DO UPDATE SET token=EXCLUDED.token, options=EXCLUDED.options, updated_at=NOW()")
        .bind(app.connection)
        .bind(user)
        .bind(sealed)
        .bind(options)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Disconnects the person's Globus account: their tokens are deleted, then revoked at
/// Globus. They are deleted even when Globus cannot be reached; the answer says whether
/// Globus took them all back within `REVOKE_WAIT`. Revoking goes on after that, also
/// when the page has gone.
async fn disconnect(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let connections = connections(&s)?;
    let app = connections
        .globus_app()
        .await?
        .ok_or_else(|| ApiError::feature_off("Globus is not set up on this server"))?;
    // Sign-ins go first: one whose code is being traded then saves nothing, and one
    // that saved already has its tokens found below.
    sqlx::query("DELETE FROM globus_sign_ins WHERE owner_id=$1")
        .bind(user.id)
        .execute(&connections.pool)
        .await?;
    let sealed: Option<Vec<u8>> = sqlx::query_scalar(
        "DELETE FROM connection_credentials WHERE connection_id=$1 AND user_id=$2 RETURNING token",
    )
    .bind(app.connection)
    .bind(user.id)
    .fetch_optional(&connections.pool)
    .await?;
    let held =
        sealed.and_then(|sealed| connections.globus_opened(app.connection, user.id, &sealed));
    let revoked = match held {
        Some(tokens) => {
            let connections = connections.clone();
            let revoking =
                tokio::spawn(async move { connections.globus_revoke(&app, &tokens).await });
            matches!(
                tokio::time::timeout(REVOKE_WAIT, revoking).await,
                Ok(Ok(true))
            )
        }
        None => true,
    };
    let mut answer = view(&s, &connections, &user).await?;
    answer["revoked"] = json!(revoked);
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_credentials_answer_says_whether_globus_took_the_app() {
        assert_eq!(app_check(&Ok((200, json!({})))), AppCheck::Accepted);
        for refused in [400, 401, 403] {
            assert_eq!(
                app_check(&Ok((refused, json!({"error": "invalid_client"})))),
                AppCheck::Refused
            );
        }
        assert_eq!(app_check(&Ok((401, Value::Null))), AppCheck::Refused);
        for unchecked in [
            Ok((400, json!({"error": "invalid_scope"}))),
            Ok((403, Value::Null)),
            Ok((500, Value::Null)),
            Ok((503, Value::Null)),
            Ok((429, Value::Null)),
            Err(()),
        ] {
            assert_eq!(app_check(&unchecked), AppCheck::Unchecked);
        }
    }

    #[test]
    fn the_transfer_token_is_found_by_its_resource_server() {
        let both = json!({
            "resource_server": "auth.globus.org", "access_token": "auth-a", "refresh_token": "auth-r", "expires_in": 172800, "scope": "openid profile email",
            "other_tokens": [
                {"resource_server": "groups.api.globus.org", "access_token": "groups-a"},
                {"resource_server": "transfer.api.globus.org", "access_token": "transfer-a", "refresh_token": "transfer-r", "expires_in": 3600, "scope": TRANSFER_SCOPE}
            ]
        });
        assert_eq!(
            granted(&both, TRANSFER_SERVER),
            Some(Granted {
                access: "transfer-a".into(),
                refresh: Some("transfer-r".into()),
                expires_in: 3600,
                scope: TRANSFER_SCOPE.into()
            })
        );
        assert_eq!(granted(&both, AUTH_SERVER).unwrap().access, "auth-a");
        // Asked alone, the Transfer token is the top-level one.
        let alone = json!({"resource_server": "transfer.api.globus.org", "access_token": "t", "expires_in": 60});
        assert_eq!(granted(&alone, TRANSFER_SERVER).unwrap().refresh, None);
        assert_eq!(granted(&alone, AUTH_SERVER), None);
        assert_eq!(
            granted(
                &json!({"other_tokens": [{"resource_server": "transfer.api.globus.org"}]}),
                TRANSFER_SERVER
            ),
            None
        );
    }

    #[test]
    fn only_transfer_scopes_and_documented_sign_in_parameters_go_to_globus() {
        let consent = format!("{TRANSFER_SCOPE}[*https://auth.globus.org/scopes/6c54cade-bde5-45c1-bdea-f4bd71dba2cc/data_access *https://auth.globus.org/scopes/31ce9ba0-6e1b-4e9a-9e3a-4c1b1b6d2b3f/data_access]");
        assert!(transfer_scope(TRANSFER_SCOPE));
        assert!(transfer_scope(&consent));
        for bad in [
            "urn:globus:auth:scope:groups.api.globus.org:all",
            &format!("{TRANSFER_SCOPE}[]"),
            &format!("{TRANSFER_SCOPE}[*https://evil.example/scopes/x/data_access]"),
            &format!("{TRANSFER_SCOPE} openid"),
        ] {
            assert!(!transfer_scope(bad), "{bad}");
        }
        let none = serde_json::Map::new();
        assert_eq!(
            scopes_for(&[], &none).unwrap(),
            format!("openid profile email offline_access {TRANSFER_SCOPE}")
        );
        assert!(scopes_for(std::slice::from_ref(&consent), &none)
            .unwrap()
            .ends_with(&consent));
        assert!(scopes_for(&["openid".into()], &none).is_err());

        let asked = json!({
            "session_message": "Use your university identity\u{7}",
            "session_required_identities": ["8f3c1d0a-0000-4000-8000-000000000001", "ada@uni.example"],
            "session_required_single_domain": "uni.example",
            "session_required_mfa": true,
            "prompt": "login",
            "required_scopes": [consent],
            "something_new": "x"
        });
        let query = authorization_query(asked.as_object().unwrap()).unwrap();
        assert_eq!(
            query,
            vec![
                ("prompt", "login".to_owned()),
                ("session_message", "Use your university identity".to_owned()),
                (
                    "session_required_identities",
                    "8f3c1d0a-0000-4000-8000-000000000001,ada@uni.example".to_owned()
                ),
                ("session_required_mfa", "true".to_owned()),
                ("session_required_single_domain", "uni.example".to_owned()),
            ]
        );
        let sneaky =
            json!({"session_required_identities": ["a&redirect_uri=https://evil.example"]});
        assert!(authorization_query(sneaky.as_object().unwrap()).is_err());
    }

    #[test]
    fn a_person_comes_back_only_to_a_page_of_this_site() {
        assert_eq!(back_to(Some("/chat/abc?x=1")), "/chat/abc?x=1");
        for bad in [
            "//evil.example",
            "https://evil.example",
            "/\\evil",
            "/api/globus/callback",
            "/a\nb",
        ] {
            assert_eq!(back_to(Some(bad)), SETTINGS, "{bad}");
        }
        assert_eq!(back_to(None), SETTINGS);
        assert!(redirect_allowed("https://chat.example.edu"));
        assert!(redirect_allowed("http://localhost:8085"));
        assert!(!redirect_allowed("http://chat.example.edu"));
        assert_eq!(
            redirect_uri("https://chat.example.edu/"),
            "https://chat.example.edu/api/globus/callback"
        );
    }
}
