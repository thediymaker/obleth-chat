//! Kubernetes workspaces attached to conversations. Each user gets one pod and one
//! volume in a dedicated namespace; each conversation's workspace is a project
//! folder in it with its own dev server port and preview origin. Agent tools run
//! through exec.
pub mod check;
pub mod console;
pub mod kube;
pub mod preview;
pub mod terminal;
pub mod tools;
pub mod versions;

use crate::config::env::{choice, number, text};
use crate::{auth::Identity, error::ApiError, AppState};
use anyhow::{bail, Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use rand::{distributions::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use kube::Kube;

#[derive(Clone)]
pub struct SandboxConfig {
    pub namespace: String,
    pub image: String,
    pub runtime_class: Option<String>,
    pub storage_class: Option<String>,
    pub storage: String,
    /// `storage` in bytes: the most a user's workspace may hold.
    pub disk_limit: u64,
    pub cpu_limit: String,
    pub memory_limit: String,
    pub everyone: bool,
    /// The most workspace and browser pods Chat runs at once.
    pub slots: usize,
    /// Unset turns previews off; workspaces still run.
    pub preview_domain: Option<String>,
    /// Added to each preview's first label (`<slug><suffix>.<domain>`), so two
    /// Chats can share one wildcard domain and certificate. Usually empty.
    pub preview_suffix: String,
    pub preview_scheme: String,
    pub chat_origin: String,
    pub idle: Duration,
    /// How long after its last use a person's volume, and their browser profile, is
    /// deleted. `None`, the default, keeps every volume: Chat deletes one only where an
    /// administrator set a time.
    pub retention: Option<Duration>,
}

/// The server is not set up for workspaces.
pub(crate) fn not_enabled() -> ApiError {
    ApiError::feature_off("Workspaces are not enabled on this server")
}

impl SandboxConfig {
    /// Workspaces run in Chat's own namespace when Chat runs in Kubernetes with a
    /// service account token, or in OBLETH_CHAT_SANDBOX_NAMESPACE, unless
    /// OBLETH_CHAT_WORKSPACES=off. `Ok(Err(reason))` says why they are off.
    pub fn from_env(origin: &Url) -> Result<Result<Self, String>> {
        if !choice("OBLETH_CHAT_WORKSPACES", &[("auto", true), ("off", false)])?.unwrap_or(true) {
            return Ok(Err("Turned off with OBLETH_CHAT_WORKSPACES=off".into()));
        }
        let Some(namespace) = text("OBLETH_CHAT_SANDBOX_NAMESPACE").or_else(kube::own_namespace)
        else {
            return Ok(Err(
                "Chat is not running in Kubernetes with a service account token".into(),
            ));
        };
        let image = text("OBLETH_CHAT_SANDBOX_IMAGE").unwrap_or_else(|| release_image("workspace"));
        let preview_domain = text("OBLETH_CHAT_PREVIEW_DOMAIN").map(|d| d.to_ascii_lowercase());
        let preview_suffix = text("OBLETH_CHAT_PREVIEW_HOST_SUFFIX")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !preview_suffix.is_empty()
            && !(preview_suffix.len() <= 16
                && preview_suffix.starts_with('-')
                && !preview_suffix.ends_with('-')
                && preview_suffix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-'))
        {
            bail!("OBLETH_CHAT_PREVIEW_HOST_SUFFIX must start with - and hold letters, digits and dashes, such as -dev");
        }
        if let Some(domain) = &preview_domain {
            if !domain.split('.').all(|label| {
                !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            }) || !domain.contains('.')
            {
                bail!("OBLETH_CHAT_PREVIEW_DOMAIN must be a domain such as sbx.example.com");
            }
            if origin
                .host_str()
                .is_some_and(|host| host == domain || host.ends_with(&format!(".{domain}")))
            {
                bail!("The preview domain must not contain the Chat origin");
            }
        }
        // Minutes, up to 90 days.
        let minutes = |key: &str, default: u64| -> Result<Duration> {
            let value = number(key, 5..=60 * 24 * 90)?.unwrap_or(default);
            Ok(Duration::from_secs(value * 60))
        };
        let everyone = choice(
            "OBLETH_CHAT_SANDBOX_ACCESS",
            &[("admins", false), ("everyone", true)],
        )?
        .unwrap_or(false);
        let storage = text("OBLETH_CHAT_SANDBOX_STORAGE").unwrap_or_else(|| "10Gi".into());
        let disk_limit = quantity_bytes(&storage)
            .context("OBLETH_CHAT_SANDBOX_STORAGE must be a size such as 10Gi")?;
        let slots = number("OBLETH_CHAT_SANDBOX_SLOTS", 1..=10_000)?.unwrap_or(8);
        Ok(Ok(Self {
            namespace,
            image,
            runtime_class: text("OBLETH_CHAT_SANDBOX_RUNTIME_CLASS"),
            storage_class: text("OBLETH_CHAT_SANDBOX_STORAGE_CLASS"),
            storage,
            disk_limit,
            cpu_limit: text("OBLETH_CHAT_SANDBOX_CPU").unwrap_or_else(|| "2".into()),
            memory_limit: text("OBLETH_CHAT_SANDBOX_MEMORY").unwrap_or_else(|| "4Gi".into()),
            everyone,
            slots,
            preview_scheme: if origin.scheme() == "https" {
                "https"
            } else {
                "http"
            }
            .into(),
            chat_origin: origin.origin().ascii_serialization(),
            preview_domain,
            preview_suffix,
            idle: minutes("OBLETH_CHAT_SANDBOX_IDLE_MINUTES", 60)?,
            retention: number("OBLETH_CHAT_SANDBOX_RETENTION_MINUTES", 5..=60 * 24 * 3650)?
                .map(|minutes: u64| Duration::from_secs(minutes * 60)),
        }))
    }
}

/// A conversation's workspace: a project folder in its owner's pod. Status, address
/// and errors belong to the pod.
#[derive(Clone, Debug, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Sandbox {
    pub id: Uuid,
    pub conversation_id: Uuid,
    #[serde(skip)]
    pub owner_id: Uuid,
    /// Project folder name and preview host label.
    #[serde(skip)]
    pub slug: String,
    #[serde(skip)]
    pub pod_id: Uuid,
    #[serde(skip)]
    pub pod_slug: String,
    pub status: String,
    #[serde(skip)]
    pub pod_ip: Option<String>,
    /// The port Chat gives this project's dev server.
    #[serde(skip)]
    pub port: i32,
    pub preview_port: Option<i32>,
    /// The preview's server runs code for whoever opens it, so it is never shared.
    #[serde(skip)]
    pub owner_only: bool,
    /// Which start of a server this record is of.
    #[serde(skip)]
    pub server_starts: i64,
    pub error_message: Option<String>,
    /// Size of the owner's whole workspace volume when last measured.
    pub disk_bytes: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

impl Sandbox {
    pub fn pod_name(&self) -> String {
        pod_name(&self.pod_slug)
    }
    pub fn dir(&self) -> String {
        format!("/workspace/{}", self.slug)
    }
}

/// A person's workspace pod on its own, for work that belongs to none of their chats.
#[derive(Clone, Debug)]
pub struct OwnPod {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub slug: String,
    /// Size of the whole workspace volume when last measured.
    pub disk_bytes: Option<i64>,
}

impl OwnPod {
    pub fn name(&self) -> String {
        pod_name(&self.slug)
    }
}

pub(crate) fn pod_name(slug: &str) -> String {
    format!("sbx-{slug}")
}

fn new_slug() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .take(16)
        .map(char::from)
        .collect()
}

const SELECT: &str = "SELECT s.id,s.conversation_id,s.owner_id,s.slug,s.pod_id,p.slug AS pod_slug,p.status,p.pod_ip,s.port,s.preview_port,s.owner_only,s.server_starts,p.error_message,p.disk_bytes,s.created_at,s.last_used_at FROM sandboxes s JOIN sandbox_pods p ON p.id=s.pod_id";
/// How often a running workspace's disk use is measured.
const DISK_CHECK: Duration = Duration::from_secs(5 * 60);
/// A start still recorded as starting this long after it began lost its replica
/// (a start gives up within four minutes), and the reconciler settles it.
pub(crate) const START_OVERDUE: Duration = Duration::from_secs(5 * 60);
/// Dev servers of projects unused this long are stopped; the pod keeps running.
const SERVER_IDLE: Duration = Duration::from_secs(30 * 60);
/// How long a confirmed pod address is trusted before the API server is asked again.
const POD_CHECK: Duration = Duration::from_secs(5);
/// While the API server does not answer, an address confirmed this recently is still
/// trusted, so a brief API outage does not break open previews.
const POD_CHECK_GRACE: Duration = Duration::from_secs(60);
/// Marks a pod record stopped when it still holds the address that went stale; a pod
/// started since keeps its record. Its projects' dev servers went with the pod.
const STOP_STALE: &str = "WITH p AS (UPDATE sandbox_pods SET status='stopped',pod_ip=NULL WHERE id=$1 AND status='running' AND pod_ip=$2 RETURNING id) UPDATE sandboxes SET preview_port=NULL WHERE pod_id IN (SELECT id FROM p)";
/// Marks a pod stopped and its preview closed in one statement, so no reader sees one
/// without the other.
const STOPPED: &str = "WITH p AS (UPDATE sandbox_pods SET status='stopped',pod_ip=NULL WHERE id=$1 RETURNING id) UPDATE sandboxes SET preview_port=NULL WHERE pod_id IN (SELECT id FROM p)";

/// What a person is told when no workspace slot is free.
const SLOTS_TAKEN: &str = "All workspace slots are in use right now. Try again in a few minutes.";
/// How long after a start found no free slot a reader's visit tries another.
const SLOTS_RETRY: chrono::Duration = chrono::Duration::seconds(30);

/// How a pod's start began.
enum Begun {
    /// It runs already, at this address.
    Ready(String),
    /// It is on its way, made by this start or by an earlier one.
    Starting { created: bool },
}

#[derive(Clone)]
pub struct Sandboxes {
    inner: Arc<Inner>,
}
struct Inner {
    config: SandboxConfig,
    kube: Kube,
    pool: PgPool,
    http: reqwest::Client,
    key: OnceCell<Vec<u8>>,
    /// Pod name to the address last confirmed for it, and when.
    confirmed: Mutex<HashMap<String, (String, Instant)>>,
    /// One pod check at a time per pod name; requests arriving meanwhile wait for it.
    checks: Turns,
    /// One start at a time per pod: chats starting the same pod at once wait for the
    /// first, then find it running, rather than each taking the slot lock.
    starts: Turns,
    /// One look at, and start of, a project's server at a time, by project slug.
    servers: Turns,
    /// The pods each person who does not own them woke lately, and when.
    woken: Mutex<HashMap<Uuid, HashMap<Uuid, Instant>>>,
    /// Preview sign-ins confirmed live, and when.
    sign_ins: Mutex<HashMap<preview::Grant, Instant>>,
    /// Provider grants, when sign-ins follow them (OBLETH_CHAT_GATEWAY_AUTH=forward).
    grants: std::sync::OnceLock<crate::auth::grants::Grants>,
    /// Whether sessions that began with a password still count.
    password_sessions: std::sync::atomic::AtomicBool,
    /// The last reading of every pod's CPU and memory, kept a few seconds so that many
    /// open pages ask the cluster once between them.
    usage: tokio::sync::Mutex<Option<(Instant, PodUsage)>>,
    /// Volumes without a record that the log already named, so each is named once.
    unknown_volumes: Mutex<std::collections::HashSet<String>>,
}

/// CPU in millicores and memory in bytes, by pod name.
type PodUsage = HashMap<String, (i64, i64)>;

/// One at a time per key, within this replica: callers for a key held wait their
/// turn, and a key nobody holds or waits for is forgotten.
#[derive(Default)]
pub(crate) struct Turns(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

pub(crate) struct Turn<'a> {
    turns: &'a Turns,
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Turns {
    pub(crate) async fn take(&self, key: &str) -> Turn<'_> {
        let lock = self
            .0
            .lock()
            .unwrap()
            .entry(key.to_owned())
            .or_default()
            .clone();
        Turn {
            turns: self,
            held: Some(lock.lock_owned().await),
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.held.take();
        self.turns
            .0
            .lock()
            .unwrap()
            .retain(|_, lock| Arc::strong_count(lock) > 1);
    }
}

/// How long one reading of the pods' CPU and memory answers for.
const USAGE_FRESH: Duration = Duration::from_secs(15);

impl Sandboxes {
    pub fn new(config: SandboxConfig, pool: PgPool) -> Result<Self> {
        let kube = Kube::from_env(config.namespace.clone())?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                kube,
                pool,
                http,
                key: OnceCell::new(),
                confirmed: Mutex::default(),
                checks: Turns::default(),
                starts: Turns::default(),
                servers: Turns::default(),
                woken: Mutex::default(),
                sign_ins: Mutex::default(),
                grants: std::sync::OnceLock::new(),
                password_sessions: std::sync::atomic::AtomicBool::new(true),
                usage: tokio::sync::Mutex::default(),
                unknown_volumes: Mutex::default(),
            }),
        })
    }
    /// Ends a preview's access when the provider ends the grant of the sign-in it
    /// was opened from, or, with passwords off, when that sign-in began with a
    /// password, as every other request does.
    pub fn follow_sign_ins(
        &self,
        grants: Option<crate::auth::grants::Grants>,
        password_sign_in: bool,
    ) {
        if let Some(grants) = grants {
            let _ = self.inner.grants.set(grants);
        }
        self.inner
            .password_sessions
            .store(password_sign_in, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn config(&self) -> &SandboxConfig {
        &self.inner.config
    }
    /// CPU and memory now for every pod in the namespace, by pod name; none when the
    /// cluster's metrics cannot be read.
    /// One pod's CPU in millicores and memory in bytes, from a reading at most a few
    /// seconds old; none when the cluster's metrics cannot be read or do not know it yet.
    pub async fn usage_of(&self, pod: &str) -> Option<(i64, i64)> {
        let mut kept = self.inner.usage.lock().await;
        if !matches!(&*kept, Some((at, _)) if at.elapsed() < USAGE_FRESH) {
            *kept = Some((Instant::now(), self.pod_usage().await?));
        }
        kept.as_ref()?.1.get(pod).copied()
    }
    pub async fn pod_usage(&self) -> Option<PodUsage> {
        match self.inner.kube.pod_usage().await {
            Ok(usage) => Some(usage),
            Err(error) => {
                tracing::debug!("no pod metrics: {error:#}");
                None
            }
        }
    }
    /// Stops the owner's workspace pod for an administrator, as going idle does; the
    /// files stay. False when it was not running.
    pub async fn stop_owner(&self, owner: Uuid) -> Result<bool> {
        let pod: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id,slug FROM sandbox_pods WHERE owner_id=$1 AND status IN ('starting','running','error')",
        )
        .bind(owner)
        .fetch_optional(&self.inner.pool)
        .await?;
        let Some((id, slug)) = pod else {
            return Ok(false);
        };
        self.inner.kube.delete("pods", &pod_name(&slug)).await?;
        sqlx::query(STOPPED)
            .bind(id)
            .execute(&self.inner.pool)
            .await?;
        Ok(true)
    }

    /// After some of the owner's chats were deleted, stops what was theirs alone: their
    /// projects' dev servers, and their folders go as `tools::forget_deleted` takes them.
    /// When no chat has a workspace in the pod any more and no paper builds there, the pod
    /// stops as going idle does; the volume and its files stay.
    pub async fn chats_deleted(&self, owner: Uuid) -> Result<()> {
        let pool = &self.inner.pool;
        let pod: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id,slug FROM sandbox_pods WHERE owner_id=$1 AND status IN ('starting','running','error')",
        )
        .bind(owner)
        .fetch_optional(pool)
        .await?;
        let Some((id, slug)) = pod else {
            return Ok(());
        };
        let left = sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE s.pod_id=$1 LIMIT 1"
        )))
        .bind(id)
        .fetch_optional(pool)
        .await?;
        if let Some(sandbox) = left {
            if sandbox.status == "running" {
                tools::forget_deleted(self, &sandbox).await;
            }
            return Ok(());
        }
        // Marked stopped first, and only while still empty and unused by a paper build,
        // so a workspace created or a build begun meanwhile keeps the pod. The stop stays
        // owed until the cluster took it, for the reconciler to retry.
        let stopped: i64 = sqlx::query_scalar(
            "WITH p AS (UPDATE sandbox_pods SET status='stopped',pod_ip=NULL,stop_owed=TRUE WHERE id=$1 \
             AND NOT EXISTS (SELECT 1 FROM sandboxes WHERE pod_id=$1) \
             AND NOT EXISTS (SELECT 1 FROM paper_builds WHERE owner_id=$2 AND status='running' AND claimed_until>NOW()) \
             RETURNING id) SELECT COUNT(*) FROM p",
        )
        .bind(id)
        .bind(owner)
        .fetch_one(pool)
        .await?;
        if stopped > 0 {
            self.stop_emptied(id, &slug).await?;
        }
        Ok(())
    }

    /// Finishes stopping a pod no chat has a workspace in any more: removes the folders
    /// of deleted chats while the pod still runs, then deletes the pod. The stop stays
    /// owed if the delete fails; a folder not removed stays on the list for the next start.
    async fn stop_emptied(&self, id: Uuid, slug: &str) -> Result<()> {
        self.prune(id, slug).await;
        self.inner.kube.delete("pods", &pod_name(slug)).await?;
        sqlx::query("UPDATE sandbox_pods SET stop_owed=FALSE WHERE id=$1 AND status='stopped'")
            .bind(id)
            .execute(&self.inner.pool)
            .await?;
        Ok(())
    }

    /// Whether the owner's workspace holds more than its storage size.
    pub fn full(&self, sandbox: &Sandbox) -> bool {
        sandbox
            .disk_bytes
            .is_some_and(|used| used as u64 > self.inner.config.disk_limit)
    }

    /// Whether the person's workspace holds more than its storage size.
    pub fn pod_full(&self, pod: &OwnPod) -> bool {
        pod.disk_bytes
            .is_some_and(|used| used as u64 > self.inner.config.disk_limit)
    }

    /// Measures the owner's whole workspace volume and stores the result.
    pub async fn measure(&self, sandbox: &Sandbox) -> Option<i64> {
        let script = "du -sk /workspace 2>/dev/null | cut -f1";
        let output = tokio::time::timeout(
            Duration::from_secs(120),
            self.exec(sandbox, &["sh", "-c", script], None),
        )
        .await
        .ok()?
        .ok()?;
        let bytes = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<i64>()
            .ok()?
            .saturating_mul(1024);
        let _ =
            sqlx::query("UPDATE sandbox_pods SET disk_bytes=$2,disk_checked_at=NOW() WHERE id=$1")
                .bind(sandbox.pod_id)
                .bind(bytes)
                .execute(&self.inner.pool)
                .await;
        Some(bytes)
    }

    /// The project folder names of a pod's workspaces.
    pub async fn slugs(&self, pod: Uuid) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT slug FROM sandboxes WHERE pod_id=$1")
                .bind(pod)
                .fetch_all(&self.inner.pool)
                .await?,
        )
    }

    /// The folders on this pod's volume whose workspace record Chat deleted, with
    /// its chat or on its own. They are the only folders Chat removes: one that has
    /// no record, as after restoring an older database backup, is left where it is.
    pub(crate) async fn released_folders(&self, pod: Uuid) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT r.slug FROM sandbox_folders_released r WHERE r.pod_id=$1 \
             AND NOT EXISTS (SELECT 1 FROM sandboxes s WHERE s.slug=r.slug) ORDER BY r.slug",
        )
        .bind(pod)
        .fetch_all(&self.inner.pool)
        .await?)
    }

    /// Forgets released folders once they are off the volume.
    pub(crate) async fn folders_removed(&self, pod: Uuid, slugs: &[String]) {
        if let Err(error) =
            sqlx::query("DELETE FROM sandbox_folders_released WHERE pod_id=$1 AND slug=ANY($2)")
                .bind(pod)
                .bind(slugs)
                .execute(&self.inner.pool)
                .await
        {
            tracing::warn!("could not forget removed workspace folders: {error}");
        }
    }

    pub fn allowed(&self, user: &Identity) -> bool {
        self.inner.config.everyone || user.is_admin()
    }

    /// Whether an account is enabled and may still use workspaces, for work that runs
    /// without anyone signed in.
    pub async fn owner_allowed(&self, owner: Uuid) -> Result<bool, ApiError> {
        let user = crate::background::identity_of(&self.inner.pool, owner).await?;
        Ok(user.is_some_and(|user| self.allowed(&user)))
    }

    /// Whether the owner's pod still runs at the address on record. Pods are evicted,
    /// deleted or lost with their node, and their address can go to another pod, so a
    /// pod that is gone or changed marks the record stopped. A confirmation is
    /// trusted for a few seconds, and for a minute while the API server does not
    /// answer. Concurrent requests for one pod share a single check.
    pub async fn confirm_pod(&self, sandbox: &Sandbox) -> Result<bool, ApiError> {
        let Some(ip) = sandbox.pod_ip.as_deref() else {
            return Ok(false);
        };
        let name = sandbox.pod_name();
        let confirmed_within = |limit: Duration| {
            self.inner
                .confirmed
                .lock()
                .unwrap()
                .get(&name)
                .is_some_and(|(known, at)| known == ip && at.elapsed() < limit)
        };
        if confirmed_within(POD_CHECK) {
            return Ok(true);
        }
        let _turn = self.inner.checks.take(&name).await;
        if confirmed_within(POD_CHECK) {
            return Ok(true);
        }
        let pod = match self.inner.kube.get("pods", &name).await {
            Ok(pod) => pod,
            Err(error) => {
                tracing::warn!("could not check the workspace pod: {error:#}");
                if confirmed_within(POD_CHECK_GRACE) {
                    return Ok(true);
                }
                return Err(ApiError::unavailable(
                    "The workspace could not be reached. Try again in a moment.",
                ));
            }
        };
        let serving = pod.is_some_and(|pod| serves(&pod, &sandbox.pod_slug, ip));
        {
            let mut confirmed = self.inner.confirmed.lock().unwrap();
            confirmed.retain(|_, (_, at)| at.elapsed() < POD_CHECK_GRACE);
            if serving {
                confirmed.insert(name.clone(), (ip.to_owned(), Instant::now()));
                return Ok(true);
            }
            confirmed.remove(&name);
        }
        tracing::info!(pod=%name, "workspace pod is gone or moved; marking it stopped");
        sqlx::query(STOP_STALE)
            .bind(sandbox.pod_id)
            .bind(ip)
            .execute(&self.inner.pool)
            .await?;
        Ok(false)
    }

    /// The workspace's preview address, when previews are set up.
    pub fn preview_origin(&self, sandbox: &Sandbox) -> Option<String> {
        let c = &self.inner.config;
        let domain = c.preview_domain.as_ref()?;
        Some(format!(
            "{}://{}{}.{domain}",
            c.preview_scheme, sandbox.slug, c.preview_suffix
        ))
    }

    pub async fn get(&self, owner: Uuid, conversation: Uuid) -> Result<Option<Sandbox>, ApiError> {
        Ok(sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE s.conversation_id=$1 AND s.owner_id=$2"
        )))
        .bind(conversation)
        .bind(owner)
        .fetch_optional(&self.inner.pool)
        .await?)
    }
    /// A person's projects with their conversation titles, most recently used first.
    pub async fn list(&self, owner: Uuid) -> Result<Vec<(Sandbox, String)>, ApiError> {
        let projects = sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE s.owner_id=$1 ORDER BY s.last_used_at DESC"
        )))
        .bind(owner)
        .fetch_all(&self.inner.pool)
        .await?;
        let ids: Vec<Uuid> = projects.iter().map(|p| p.conversation_id).collect();
        let titles: std::collections::HashMap<Uuid, String> =
            sqlx::query_as("SELECT id,title FROM conversations WHERE owner_id=$1 AND id=ANY($2)")
                .bind(owner)
                .bind(&ids)
                .fetch_all(&self.inner.pool)
                .await?
                .into_iter()
                .collect();
        Ok(projects
            .into_iter()
            .map(|p| {
                let title = titles.get(&p.conversation_id).cloned().unwrap_or_default();
                (p, title)
            })
            .collect())
    }
    async fn by_id(&self, id: Uuid) -> Result<Option<Sandbox>, ApiError> {
        Ok(
            sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE s.id=$1")))
                .bind(id)
                .fetch_optional(&self.inner.pool)
                .await?,
        )
    }
    /// The workspace at a preview address when `viewer` may see its preview: its owner
    /// may still use workspaces (as `allowed` decides), and the viewer is the owner or
    /// can read the workspace's chat, its owner shared the app with it, and its server
    /// does not run code for whoever opens it. Asked on every request, so unsharing the
    /// chat or its app or disabling the owner ends access at once.
    pub async fn viewable(&self, slug: &str, viewer: Uuid) -> Result<Option<Sandbox>, ApiError> {
        Ok(sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!(
            "{SELECT} JOIN conversations c ON c.id=s.conversation_id JOIN users o ON o.id=s.owner_id \
             WHERE s.slug=$2 AND o.enabled AND ($3 OR o.role='admin') AND (s.owner_id=$1 OR (c.share_preview AND NOT s.owner_only AND {sees}))",
            sees = crate::shares::SEES
        )))
        .bind(viewer)
        .bind(slug)
        .bind(self.inner.config.everyone)
        .fetch_optional(&self.inner.pool)
        .await?)
    }

    /// Whether `viewer`, who does not own this workspace, may wake it now: the ones they
    /// woke and that may still run take at most half the slots, so one person's visits
    /// never keep owners out of their own workspaces. Counted on this replica.
    fn may_wake(&self, sandbox: &Sandbox, viewer: Uuid) -> bool {
        let share = (self.inner.config.slots / 2).max(1);
        let idle = self.inner.config.idle;
        let mut woken = self.inner.woken.lock().unwrap();
        woken.retain(|_, pods| {
            pods.retain(|_, at| at.elapsed() < idle);
            !pods.is_empty()
        });
        let pods = woken.entry(viewer).or_default();
        let may = pods.contains_key(&sandbox.pod_id) || pods.len() < share;
        if may {
            pods.insert(sandbox.pod_id, Instant::now());
        }
        may
    }

    /// When the last start of the workspace's pod began, if one did.
    async fn started_at(&self, sandbox: &Sandbox) -> Result<Option<DateTime<Utc>>, ApiError> {
        let at: Option<Option<DateTime<Utc>>> =
            sqlx::query_scalar("SELECT starting_since FROM sandbox_pods WHERE id=$1")
                .bind(sandbox.pod_id)
                .fetch_optional(&self.inner.pool)
                .await?;
        Ok(at.flatten())
    }

    /// Starts the workspace's pod and then its project's dev server, in the background.
    pub fn wake(&self, sandbox: &Sandbox) {
        let this = self.clone();
        let starting = sandbox.clone();
        tokio::spawn(async move {
            if let Ok(running) = this.ensure_running(&starting).await {
                // This workspace's port may be one a deleted chat's server still holds.
                tools::forget_deleted(&this, &running).await;
                if let Err(error) = tools::ensure_dev_server(&this, &running).await {
                    tracing::warn!("could not restart the workspace server: {error}");
                }
            }
        });
    }

    /// Creates the workspace for an owned conversation (idempotent): the owner's pod
    /// record if needed and a project with a free port, then starts the pod and the
    /// project's dev server in the background.
    pub async fn create(&self, owner: Uuid, conversation: Uuid) -> Result<Sandbox, ApiError> {
        let owned: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM conversations WHERE id=$1 AND owner_id=$2")
                .bind(conversation)
                .bind(owner)
                .fetch_optional(&self.inner.pool)
                .await?;
        if owned.is_none() {
            return Err(ApiError::not_found());
        }
        let pool = &self.inner.pool;
        sqlx::query("INSERT INTO sandbox_pods(id,owner_id,slug) VALUES($1,$2,$3) ON CONFLICT (owner_id) DO NOTHING")
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(new_slug())
            .execute(pool)
            .await?;
        let pod: Uuid = sqlx::query_scalar("SELECT id FROM sandbox_pods WHERE owner_id=$1")
            .bind(owner)
            .fetch_one(pool)
            .await?;
        // A concurrent create can take the same port; the unique constraint makes it retry.
        let mut sandbox = self.get(owner, conversation).await?;
        for _ in 0..5 {
            if sandbox.is_some() {
                break;
            }
            let port: Option<i32> = sqlx::query_scalar("SELECT p FROM generate_series(3000,3999) p WHERE NOT EXISTS (SELECT 1 FROM sandboxes WHERE pod_id=$1 AND port=p) ORDER BY p LIMIT 1")
                .bind(pod)
                .fetch_optional(pool)
                .await?;
            let Some(port) = port else {
                return Err(ApiError::conflict(
                    "You have too many workspaces. Delete some to create more.",
                ));
            };
            sqlx::query("INSERT INTO sandboxes(id,conversation_id,owner_id,slug,pod_id,port) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
                .bind(Uuid::new_v4())
                .bind(conversation)
                .bind(owner)
                .bind(new_slug())
                .bind(pod)
                .bind(port)
                .execute(pool)
                .await?;
            sandbox = self.get(owner, conversation).await?;
        }
        let sandbox = sandbox
            .ok_or_else(|| ApiError::conflict("The workspace could not be created. Try again."))?;
        self.wake(&sandbox);
        Ok(sandbox)
    }

    /// Returns a running sandbox with a current pod address, creating or replacing
    /// the owner's pod as needed. The volume keeps /workspace across pod restarts.
    pub async fn ensure_running(&self, sandbox: &Sandbox) -> Result<Sandbox, String> {
        self.run_pod(sandbox.pod_id, &sandbox.pod_slug).await?;
        self.by_id(sandbox.id)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| "The workspace was deleted".to_string())
    }

    /// The person's own pod, running, for work of theirs that belongs to no chat, such
    /// as building a paper: their pod record is made when they never had one, and the
    /// pod is started or replaced as for a chat. It counts as use, so the idle stop
    /// waits. Work in it keeps to a folder that is no chat's.
    pub async fn own_pod(&self, owner: Uuid) -> Result<OwnPod, ApiError> {
        let pool = &self.inner.pool;
        sqlx::query("INSERT INTO sandbox_pods(id,owner_id,slug) VALUES($1,$2,$3) ON CONFLICT (owner_id) DO NOTHING")
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(new_slug())
            .execute(pool)
            .await?;
        let (id, slug): (Uuid, String) =
            sqlx::query_as("SELECT id,slug FROM sandbox_pods WHERE owner_id=$1")
                .bind(owner)
                .fetch_one(pool)
                .await?;
        self.run_pod(id, &slug).await.map_err(ApiError::upstream)?;
        let disk_bytes: Option<i64> =
            sqlx::query_scalar("SELECT disk_bytes FROM sandbox_pods WHERE id=$1")
                .bind(id)
                .fetch_optional(pool)
                .await?
                .flatten();
        Ok(OwnPod {
            id,
            owner_id: owner,
            slug,
            disk_bytes,
        })
    }

    /// Marks the person's pod used now, for work that runs a while.
    pub async fn touch_pod(&self, pod: &OwnPod) {
        let _ = sqlx::query("UPDATE sandbox_pods SET last_used_at=NOW() WHERE id=$1")
            .bind(pod.id)
            .execute(&self.inner.pool)
            .await;
    }

    /// Runs `argv` in the person's pod, keeping up to `limit` bytes per stream.
    pub async fn exec_pod(
        &self,
        pod: &OwnPod,
        argv: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<kube::ExecOutput> {
        self.inner
            .kube
            .exec_limited(&pod.name(), argv, stdin, limit)
            .await
    }

    /// Starts the pod of record `pod` when it is not running, and records the outcome.
    async fn run_pod(&self, pod: Uuid, slug: &str) -> Result<(), String> {
        // One caller at a time looks for the pod and makes it; then all of them wait for
        // it side by side, so a pod that cannot start fails them together.
        let turn = self.inner.starts.take(slug).await;
        let begun = self.start(pod, slug).await;
        drop(turn);
        let result = match begun {
            Ok(Begun::Ready(ip)) => Ok((ip, false)),
            Ok(Begun::Starting { created }) => {
                self.ready(&pod_name(slug)).await.map(|ip| (ip, created))
            }
            Err(error) => Err(error),
        };
        let pool = &self.inner.pool;
        match result {
            Ok((ip, created)) => {
                let _ = sqlx::query("UPDATE sandbox_pods SET status='running',pod_ip=$2,error_message=NULL,last_used_at=NOW(),stop_owed=FALSE WHERE id=$1")
                    .bind(pod).bind(&ip).execute(pool).await;
                if created {
                    self.prune(pod, slug).await;
                }
                Ok(())
            }
            Err(error) => {
                let message: String = format!("{error:#}").chars().take(500).collect();
                tracing::warn!(pod=%pod, "workspace did not start: {message}");
                let message = match refusal(&message) {
                    Some(Refusal::Storage) => "There is no storage left for another workspace volume. This will not clear by waiting: an administrator needs to raise the storage quota or remove volumes nobody needs.".into(),
                    Some(Refusal::Slots) => SLOTS_TAKEN.into(),
                    None => message,
                };
                let _ = sqlx::query(
                    "UPDATE sandbox_pods SET status='error',error_message=$2 WHERE id=$1",
                )
                .bind(pod)
                .bind(&message)
                .execute(pool)
                .await;
                Err(format!("The workspace could not start: {message}"))
            }
        }
    }

    /// Removes the folders of workspaces that were deleted while the pod was away.
    async fn prune(&self, pod: Uuid, slug: &str) {
        let released = match self.released_folders(pod).await {
            Ok(released) if !released.is_empty() => released,
            _ => return,
        };
        let mut argv = vec!["sh", "-c", tools::REMOVE_FOLDERS, "sh"];
        argv.extend(released.iter().map(String::as_str));
        match self.inner.kube.exec(&pod_name(slug), &argv, None).await {
            Ok(output) if output.exit_code == Some(0) => {
                self.folders_removed(pod, &released).await;
            }
            Ok(_) => tracing::warn!("could not remove the folders of deleted workspaces"),
            Err(error) => {
                tracing::warn!("could not remove the folders of deleted workspaces: {error:#}");
            }
        }
    }

    /// Makes the pod unless it is there, without waiting for it to be ready.
    async fn start(&self, pod: Uuid, slug: &str) -> Result<Begun> {
        let kube = &self.inner.kube;
        let name = pod_name(slug);
        let mut created = true;
        if let Some(pod) = kube.get("pods", &name).await? {
            match pod_state(&pod) {
                PodState::Ready(ip) => return Ok(Begun::Ready(ip)),
                PodState::Finished | PodState::Deleting => {
                    kube.delete("pods", &name).await?;
                    self.wait_gone(&name).await?;
                }
                PodState::Pending => created = false,
            }
        }
        // A record the retention released meanwhile is not started: its volume is
        // being deleted, and a new one would be deleted with it.
        let starting = sqlx::query("UPDATE sandbox_pods SET status='starting',error_message=NULL,starting_since=NOW(),stop_owed=FALSE WHERE id=$1")
            .bind(pod)
            .execute(&self.inner.pool)
            .await?
            .rows_affected();
        if starting == 0 {
            bail!("the workspace was removed for being unused. Try again");
        }
        create_volume(kube, &self.volume_manifest(slug)).await?;
        if created {
            create_pod(
                &self.inner.pool,
                kube,
                self.inner.config.slots,
                &self.pod_manifest(slug),
            )
            .await?;
        }
        Ok(Begun::Starting { created })
    }

    /// Waits for a pod that is starting, and returns its address.
    async fn ready(&self, name: &str) -> Result<String> {
        for _ in 0..180 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(pod) = self.inner.kube.get("pods", name).await? else {
                bail!("the workspace pod disappeared while starting");
            };
            match pod_state(&pod) {
                PodState::Ready(ip) => return Ok(ip),
                PodState::Finished => bail!("the workspace pod exited: {}", waiting_reason(&pod)),
                _ => {
                    let reason = waiting_reason(&pod);
                    if matches!(
                        reason.as_str(),
                        "ErrImagePull"
                            | "ImagePullBackOff"
                            | "InvalidImageName"
                            | "CreateContainerConfigError"
                    ) {
                        bail!("the workspace image could not start ({reason})");
                    }
                }
            }
        }
        bail!("the workspace pod was not ready after three minutes")
    }

    async fn wait_gone(&self, name: &str) -> Result<()> {
        for _ in 0..60 {
            if self.inner.kube.get("pods", name).await?.is_none() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        bail!("the previous workspace pod did not stop")
    }

    /// obleth.io/pod names the owner's pod record. Objects that carry the earlier
    /// per-conversation obleth.io/sandbox label instead have no record: the reconciler
    /// removes such pods and leaves such volumes.
    fn labels(slug: &str) -> Value {
        json!({"app.kubernetes.io/managed-by":"obleth-chat","app.kubernetes.io/name":"obleth-sandbox","obleth.io/pod":slug})
    }

    fn volume_manifest(&self, slug: &str) -> Value {
        let c = &self.inner.config;
        let mut spec =
            json!({"accessModes":["ReadWriteOnce"],"resources":{"requests":{"storage":c.storage}}});
        if let Some(class) = &c.storage_class {
            spec["storageClassName"] = json!(class);
        }
        json!({"apiVersion":"v1","kind":"PersistentVolumeClaim","metadata":{"name":pod_name(slug),"labels":Self::labels(slug)},"spec":spec})
    }

    /// Restricted Pod Security profile: non-root, no privilege escalation, no
    /// capabilities, default seccomp, and no service account token.
    fn pod_manifest(&self, slug: &str) -> Value {
        let c = &self.inner.config;
        let mut spec = json!({
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "hostname": "workspace",
            "restartPolicy": "Always",
            // The pause container becomes PID 1 and reaps exited dev servers.
            "shareProcessNamespace": true,
            "terminationGracePeriodSeconds": 5,
            "securityContext": {"runAsNonRoot":true,"runAsUser":1000,"runAsGroup":1000,"fsGroup":1000,"seccompProfile":{"type":"RuntimeDefault"}},
            "containers": [{
                "name": "sandbox",
                "image": c.image,
                "imagePullPolicy": "IfNotPresent",
                "command": ["sleep", "infinity"],
                "workingDir": "/workspace",
                "env": [
                    {"name":"HOME","value":"/home/node"},
                    {"name":"NEXT_TELEMETRY_DISABLED","value":"1"}
                ],
                "resources": {
                    "requests": {"cpu":"250m","memory":"512Mi","ephemeral-storage":"1Gi"},
                    "limits": {"cpu":c.cpu_limit,"memory":c.memory_limit,"ephemeral-storage":"4Gi"}
                },
                "securityContext": {"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"runAsNonRoot":true},
                "volumeMounts": [{"name":"workspace","mountPath":"/workspace"}]
            }],
            "volumes": [{"name":"workspace","persistentVolumeClaim":{"claimName":pod_name(slug)}}]
        });
        if let Some(class) = &c.runtime_class {
            spec["runtimeClassName"] = json!(class);
        }
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":pod_name(slug),"labels":Self::labels(slug)},"spec":spec})
    }

    pub async fn exec(
        &self,
        sandbox: &Sandbox,
        argv: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<kube::ExecOutput> {
        self.inner.kube.exec(&sandbox.pod_name(), argv, stdin).await
    }

    pub async fn exec_socket(&self, sandbox: &Sandbox, argv: &[&str]) -> Result<kube::ExecSocket> {
        self.inner
            .kube
            .exec_socket(&sandbox.pod_name(), argv, true, true)
            .await
    }

    pub async fn exec_limited(
        &self,
        sandbox: &Sandbox,
        argv: &[&str],
        limit: usize,
    ) -> Result<kube::ExecOutput> {
        self.inner
            .kube
            .exec_limited(&sandbox.pod_name(), argv, None, limit)
            .await
    }

    /// Runs `argv` with optional input, keeping up to `limit` bytes per stream.
    pub async fn exec_with(
        &self,
        sandbox: &Sandbox,
        argv: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<kube::ExecOutput> {
        self.inner
            .kube
            .exec_limited(&sandbox.pod_name(), argv, stdin, limit)
            .await
    }

    pub async fn touch(&self, sandbox: &Sandbox) {
        let _ = sqlx::query("WITH s AS (UPDATE sandboxes SET last_used_at=NOW() WHERE id=$1 AND last_used_at<NOW()-INTERVAL '30 seconds' RETURNING pod_id) UPDATE sandbox_pods SET last_used_at=NOW() WHERE id IN (SELECT pod_id FROM s)")
            .bind(sandbox.id)
            .execute(&self.inner.pool)
            .await;
    }

    /// Shows nothing in the preview, as a new start of its server begins: the port may be
    /// the one the last server had, and what answers there is not yet known to be one
    /// others may open. Returns the start's number.
    async fn close_preview(&self, sandbox: &Sandbox) -> Result<i64, ApiError> {
        sqlx::query_scalar(
            "UPDATE sandboxes SET preview_port=NULL,server_starts=server_starts+1 WHERE id=$1 RETURNING server_starts",
        )
        .bind(sandbox.id)
        .fetch_optional(&self.inner.pool)
        .await?
        .ok_or_else(ApiError::not_found)
    }

    /// The number of the newest start of the project's server.
    async fn server_starts(&self, sandbox: &Sandbox) -> Result<i64, ApiError> {
        sqlx::query_scalar("SELECT server_starts FROM sandboxes WHERE id=$1")
            .bind(sandbox.id)
            .fetch_optional(&self.inner.pool)
            .await?
            .ok_or_else(ApiError::not_found)
    }

    /// The port the preview shows now; the record in hand may be older.
    async fn preview_port(&self, sandbox: &Sandbox) -> Result<Option<u16>, ApiError> {
        let port: Option<Option<i32>> =
            sqlx::query_scalar("SELECT preview_port FROM sandboxes WHERE id=$1")
                .bind(sandbox.id)
                .fetch_optional(&self.inner.pool)
                .await?;
        Ok(port.flatten().and_then(|p| u16::try_from(p).ok()))
    }

    /// Keeps the command and port of the server the model started, for the next wake,
    /// unless another start came since the one with this `number`.
    async fn keep_command(
        &self,
        sandbox: &Sandbox,
        number: i64,
        command: Option<(&str, u16)>,
    ) -> Result<(), ApiError> {
        sqlx::query("UPDATE sandboxes SET server_command=$3,server_port=$4 WHERE id=$1 AND server_starts=$2")
            .bind(sandbox.id)
            .bind(number)
            .bind(command.map(|(command, _)| command))
            .bind(command.map(|(_, port)| i32::from(port)))
            .execute(&self.inner.pool)
            .await?;
        Ok(())
    }

    async fn kept_command(&self, sandbox: &Sandbox) -> Result<Option<(String, u16)>, ApiError> {
        let row: Option<(Option<String>, Option<i32>)> =
            sqlx::query_as("SELECT server_command,server_port FROM sandboxes WHERE id=$1")
                .bind(sandbox.id)
                .fetch_optional(&self.inner.pool)
                .await?;
        Ok(row.and_then(|(command, port)| Some((command?, u16::try_from(port?).ok()?))))
    }

    /// Records the port the preview shows, and whether only the owner may open it, for the
    /// start with this `number`; false when another start came since. A server once found
    /// to run code stays the owner's until the next start.
    async fn set_preview(
        &self,
        sandbox: &Sandbox,
        number: i64,
        port: u16,
        owner_only: bool,
    ) -> Result<bool, ApiError> {
        let recorded = sqlx::query("UPDATE sandboxes SET preview_port=$3,owner_only=$4 OR (owner_only AND preview_port IS NOT NULL) WHERE id=$1 AND server_starts=$2")
            .bind(sandbox.id)
            .bind(number)
            .bind(i32::from(port))
            .bind(owner_only)
            .execute(&self.inner.pool)
            .await?;
        Ok(recorded.rows_affected() > 0)
    }

    /// Deletes a conversation's project: its folder and its checkpoints, at once while
    /// the pod runs and otherwise the next time it does. The owner's volume stays, with
    /// everything else in it, and their pod stops when no chat has a workspace left.
    pub async fn destroy(&self, sandbox: &Sandbox) -> Result<()> {
        if sandbox.status == "running" {
            tools::stop_server(self, sandbox).await;
            let script = "cd /workspace && rm -rf -- \"$1\" \".obleth-checkpoints/$1.git\"";
            self.exec(sandbox, &["sh", "-c", script, "sh", &sandbox.slug], None)
                .await?;
        }
        sqlx::query("DELETE FROM sandboxes WHERE id=$1")
            .bind(sandbox.id)
            .execute(&self.inner.pool)
            .await?;
        self.chats_deleted(sandbox.owner_id).await
    }

    /// Releases a person's pod record past the retention an administrator set, only
    /// while it is still unused that long, not starting or running, and no paper build
    /// holds it, all in one statement so a wake that began meanwhile keeps it. Deleting
    /// the record commits its release, and the reconciler removes the pod and volume
    /// from that record.
    async fn expire_pod(&self, id: Uuid, retention: Duration) -> Result<()> {
        sqlx::query(
            "DELETE FROM sandbox_pods p WHERE id=$1 \
             AND last_used_at<NOW()-make_interval(secs=>$2) \
             AND status NOT IN ('starting','running') \
             AND NOT EXISTS (SELECT 1 FROM paper_builds WHERE owner_id=p.owner_id AND status='running' AND claimed_until>NOW())",
        )
        .bind(id)
        .bind(retention.as_secs() as f64)
        .execute(&self.inner.pool)
        .await?;
        Ok(())
    }

    /// One replica at a time: stop idle dev servers and idle pods (keeping their
    /// volumes), remove volumes past the retention when one is set, measure disks, mark records stopped
    /// whose pod is gone or moved, settle starts whose replica stopped before they
    /// finished, and delete pods without a record and the volumes of records Chat
    /// deleted. The transaction only holds the lock: writes go through the pool
    /// and commit at once, because `stop_stale` and the pod check update the same rows
    /// on other connections and would otherwise wait on this transaction for good.
    async fn reconcile(&self) -> Result<()> {
        let pool = &self.inner.pool;
        let mut tx = pool.begin().await?;
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtext('obleth-chat-sandbox-reconcile'))",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !locked {
            return Ok(());
        }
        let kube = &self.inner.kube;
        let idle = self.inner.config.idle.as_secs() as f64;
        if let Some(retention) = self.inner.config.retention {
            let expired: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM sandbox_pods WHERE last_used_at<NOW()-make_interval(secs=>$1)",
            )
            .bind(retention.as_secs() as f64)
            .fetch_all(&mut *tx)
            .await?;
            for id in expired {
                self.expire_pod(id, retention).await?;
            }
        }
        let idle_pods: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,slug FROM sandbox_pods WHERE status IN ('running','error') AND last_used_at<NOW()-make_interval(secs=>$1)")
            .bind(idle).fetch_all(&mut *tx).await?;
        for (id, slug) in idle_pods {
            kube.delete("pods", &pod_name(&slug)).await?;
            sqlx::query(STOPPED).bind(id).execute(pool).await?;
        }
        // Stops of emptied pods whose delete did not go through: still stopped, not started since.
        let owed: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id,slug FROM sandbox_pods WHERE stop_owed AND status='stopped'")
                .fetch_all(&mut *tx)
                .await?;
        for (id, slug) in owed {
            if let Err(error) = self.stop_emptied(id, &slug).await {
                tracing::warn!(pod=%id, "could not stop an emptied workspace pod: {error:#}");
            }
        }
        let idle_servers = sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE p.status='running' AND s.preview_port IS NOT NULL AND s.last_used_at<NOW()-make_interval(secs=>$1)")))
            .bind(SERVER_IDLE.as_secs() as f64).fetch_all(&mut *tx).await?;
        for sandbox in idle_servers {
            tools::stop_server(self, &sandbox).await;
            sqlx::query("UPDATE sandboxes SET preview_port=NULL WHERE id=$1")
                .bind(sandbox.id)
                .execute(pool)
                .await?;
        }
        // One project per running pod stands in for the pod when measuring the volume.
        let unmeasured = sqlx::query_as::<_, Sandbox>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE s.id IN (SELECT DISTINCT ON (s2.pod_id) s2.id FROM sandboxes s2 JOIN sandbox_pods p2 ON p2.id=s2.pod_id WHERE p2.status='running' AND (p2.disk_checked_at IS NULL OR p2.disk_checked_at<NOW()-make_interval(secs=>$1)) ORDER BY s2.pod_id, s2.last_used_at DESC)")))
            .bind(DISK_CHECK.as_secs() as f64).fetch_all(&mut *tx).await?;
        for sandbox in unmeasured {
            self.measure(&sandbox).await;
            tools::forget_deleted(self, &sandbox).await;
        }
        if let Err(error) = self.stop_stale().await {
            tracing::warn!("could not check workspace pods: {error:#}");
        }
        let overdue: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,slug FROM sandbox_pods WHERE status='starting' AND starting_since<NOW()-make_interval(secs=>$1)")
            .bind(START_OVERDUE.as_secs() as f64).fetch_all(&mut *tx).await?;
        for (id, slug) in overdue {
            let pod = kube.get("pods", &pod_name(&slug)).await?;
            // Only a record still overdue is settled, so a start begun since is left alone.
            let ready = match pod.as_ref().map(pod_state) {
                Some(PodState::Ready(ip)) => Some(ip),
                _ => None,
            };
            let settle = sqlx::query(if ready.is_some() {
                "UPDATE sandbox_pods SET status='running',pod_ip=$3,error_message=NULL WHERE id=$1 AND status='starting' AND starting_since<NOW()-make_interval(secs=>$2)"
            } else {
                "UPDATE sandbox_pods SET status='error',error_message='Chat restarted while the workspace was starting. Start it again.' WHERE id=$1 AND status='starting' AND starting_since<NOW()-make_interval(secs=>$2)"
            })
            .bind(id)
            .bind(START_OVERDUE.as_secs() as f64);
            match ready {
                Some(ip) => settle.bind(ip).execute(pool).await?,
                None => settle.execute(pool).await?,
            };
        }
        let mut objects = Vec::new();
        for kind in ["pods", "persistentvolumeclaims"] {
            // Browser pods share the labels for network policy but are not workspaces.
            let items = kube
                .list(
                    kind,
                    "app.kubernetes.io/managed-by=obleth-chat,!obleth.io/browser",
                )
                .await?;
            objects.push((kind, items));
        }
        // Read after listing: a record is made before its pod and volume, so one the list
        // shows is on record here, however new it is.
        let known: Vec<String> = sqlx::query_scalar("SELECT slug FROM sandbox_pods")
            .fetch_all(&mut *tx)
            .await?;
        // Volumes whose record Chat deleted: with the account, or by the retention.
        let released: Vec<String> = sqlx::query_scalar("SELECT slug FROM sandbox_volumes_released")
            .fetch_all(&mut *tx)
            .await?;
        // A folder released on a volume whose record went needs no record of its own:
        // the volume goes as a whole.
        sqlx::query("DELETE FROM sandbox_folders_released r WHERE NOT EXISTS (SELECT 1 FROM sandbox_pods p WHERE p.id=r.pod_id)")
            .execute(pool)
            .await?;
        let mut listed: Vec<String> = Vec::new();
        for (kind, items) in objects {
            for object in items {
                let labels = object.pointer("/metadata/labels");
                let slug = labels
                    .and_then(|l| l.get("obleth.io/pod"))
                    .and_then(Value::as_str);
                let Some(name) = object.pointer("/metadata/name").and_then(Value::as_str) else {
                    continue;
                };
                if kind == "persistentvolumeclaims" {
                    listed.extend(slug.map(str::to_owned));
                }
                if slug.is_some_and(|slug| known.iter().any(|k| k == slug)) {
                    continue;
                }
                // A pod holds nothing. A volume holds a person's files: it goes only when
                // Chat recorded that its record went, and is otherwise left where it is.
                if kind == "pods" || slug.is_some_and(|slug| released.iter().any(|r| r == slug)) {
                    kube.delete(kind, name).await?;
                } else if self
                    .inner
                    .unknown_volumes
                    .lock()
                    .unwrap()
                    .insert(name.to_owned())
                {
                    tracing::warn!(
                            volume = name,
                            "a workspace volume has no record in Chat's database and was left alone; delete it by hand if nobody needs its files"
                        );
                }
            }
        }
        // A released volume that is gone, or was never made, needs no record any more.
        // One still listed keeps it until its deletion went through, and a new one stays
        // an hour, for a volume the cluster was still making when its record went.
        for slug in released.iter().filter(|slug| !listed.contains(slug)) {
            sqlx::query("DELETE FROM sandbox_volumes_released WHERE slug=$1 AND released_at<NOW()-INTERVAL '1 hour'")
                .bind(slug)
                .execute(pool)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Marks records stopped whose pod was evicted, deleted or lost with its node, as
    /// their address may go to another pod. Records are read before pods are listed,
    /// so a pod started in between keeps its new address. Each record is updated on
    /// its own, outside reconcile's transaction, so no row stays locked meanwhile.
    async fn stop_stale(&self) -> Result<()> {
        let pool = &self.inner.pool;
        let running: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id,slug,pod_ip FROM sandbox_pods WHERE status='running' AND pod_ip IS NOT NULL",
        )
        .fetch_all(pool)
        .await?;
        if running.is_empty() {
            return Ok(());
        }
        let pods = self
            .inner
            .kube
            .list(
                "pods",
                "app.kubernetes.io/managed-by=obleth-chat,!obleth.io/browser",
            )
            .await?;
        for (id, slug, ip) in running {
            if !pods.iter().any(|pod| serves(pod, &slug, &ip)) {
                sqlx::query(STOP_STALE)
                    .bind(id)
                    .bind(&ip)
                    .execute(pool)
                    .await?;
            }
        }
        Ok(())
    }

    /// Whether Chat's service account may run workspaces in the namespace. The inner
    /// error names what it may not do; the outer one means the API didn't answer.
    pub async fn check_access(&self) -> Result<Result<(), String>> {
        let mut missing = Vec::new();
        for (verb, resource) in [
            ("create", "pods"),
            ("list", "pods"),
            ("delete", "pods"),
            ("create", "pods/exec"),
            ("create", "persistentvolumeclaims"),
            ("delete", "persistentvolumeclaims"),
        ] {
            if !self.inner.kube.allowed(verb, resource).await? {
                missing.push(format!("{verb} {resource}"));
            }
        }
        Ok(if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "Chat's service account may not {} in namespace {}",
                missing.join(", "),
                self.inner.config.namespace
            ))
        })
    }

    pub async fn worker(self, shutdown: CancellationToken) {
        let pass = || async {
            if let Err(error) = self.reconcile().await {
                tracing::warn!("workspace reconciliation failed: {error:#}");
            }
        };
        crate::worker::every(
            crate::worker::WORKSPACES,
            crate::worker::Start::Now,
            shutdown,
            pass,
        )
        .await
    }

    /// HMAC key shared by all replicas, created on first use.
    async fn key(&self) -> Result<&[u8], ApiError> {
        self.inner
            .key
            .get_or_try_init(|| async {
                let mut fresh = vec![0u8; 32];
                rand::thread_rng().fill(&mut fresh[..]);
                sqlx::query("INSERT INTO app_secrets(name,value) VALUES('preview-hmac',$1) ON CONFLICT (name) DO NOTHING")
                    .bind(&fresh)
                    .execute(&self.inner.pool)
                    .await?;
                let key: Vec<u8> = sqlx::query_scalar("SELECT value FROM app_secrets WHERE name='preview-hmac'")
                    .fetch_one(&self.inner.pool)
                    .await?;
                Ok::<_, ApiError>(key)
            })
            .await
            .map(Vec::as_slice)
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.inner.http
    }
}

/// This release's workspace or browser image.
pub(crate) fn release_image(name: &str) -> String {
    format!(
        "ghcr.io/thediymaker/obleth-chat/{name}:v{}",
        env!("CARGO_PKG_VERSION")
    )
}

/// Part of the error when every slot is taken; callers turn it into advice to wait.
pub(crate) const SLOTS_FULL: &str = "every workspace slot is in use";
/// Part of the error when the storage quota has no room for another volume.
pub(crate) const STORAGE_FULL: &str = "the storage quota has no room for another volume";

/// Why the cluster refused a start: storage stays full until an administrator acts,
/// while running pods free their slots as they stop.
#[derive(Debug, PartialEq)]
pub(crate) enum Refusal {
    Storage,
    Slots,
}

pub(crate) fn refusal(message: &str) -> Option<Refusal> {
    let quota = message.contains("exceeded quota");
    if message.contains(STORAGE_FULL)
        || (quota
            && (message.contains("requests.storage")
                || message.contains("persistentvolumeclaims=")))
    {
        Some(Refusal::Storage)
    } else if quota || message.contains(SLOTS_FULL) {
        Some(Refusal::Slots)
    } else {
        None
    }
}

/// Creates the volume `manifest` names unless it exists. Before a new one, a quota Chat
/// may read that has no room for it refuses here, so the cause is named before anything
/// is made; the cluster enforces the quota either way, also where Chat may not read it.
pub(crate) async fn create_volume(kube: &Kube, manifest: &Value) -> Result<()> {
    let name = manifest
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kube.get("persistentvolumeclaims", name).await?.is_some() {
        return Ok(());
    }
    let bytes = manifest
        .pointer("/spec/resources/requests/storage")
        .and_then(Value::as_str)
        .and_then(quantity_bytes)
        .unwrap_or(0);
    // Another start of the same workspace or browser may make the volume between the
    // look above and the quota read or the create, and its volume then fills the
    // quota or takes the name: a refusal with that volume there is no refusal.
    let fits = match kube.list("resourcequotas", "").await {
        Ok(quotas) => quotas.iter().all(|quota| volume_fits(quota, bytes)),
        Err(_) => true,
    };
    let refused = if fits {
        match kube.create("persistentvolumeclaims", manifest).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        }
    } else {
        anyhow::anyhow!("{STORAGE_FULL}")
    };
    after_refusal(refused, kube.get("persistentvolumeclaims", name).await)
}

/// What a refused volume comes to once the volume has been read back: a volume that is
/// there and not going was made by another start, which this one goes on with. A read
/// that fails says nothing about the volume, so the refusal stands, and the person
/// sees why the volume was refused (a full quota, say) rather than the failed read.
fn after_refusal(refused: anyhow::Error, read_back: Result<Option<Value>>) -> Result<()> {
    match read_back {
        Ok(volume) if usable(volume.as_ref()) => Ok(()),
        _ => Err(refused),
    }
}

/// Whether a volume read back after a refusal can be used: there, and not going.
fn usable(volume: Option<&Value>) -> bool {
    volume.is_some_and(|v| v.pointer("/metadata/deletionTimestamp").is_none())
}

/// Whether a quota leaves room for one more volume of `bytes`. A limit it does not set,
/// or reports in a form not read here, leaves room.
fn volume_fits(quota: &Value, bytes: u64) -> bool {
    let left = |key: &str| {
        let read = |side: &str| {
            quota
                .pointer(&format!("/status/{side}/{key}"))
                .and_then(Value::as_str)
                .and_then(quantity_bytes)
        };
        Some(read("hard")?.saturating_sub(read("used").unwrap_or(0)))
    };
    left("requests.storage").is_none_or(|left| left >= bytes)
        && left("persistentvolumeclaims").is_none_or(|left| left >= 1)
}

/// Creates a workspace or browser pod unless it is already there or `slots` of Chat's
/// pods already run. Replicas take turns, so together they never go over.
pub(crate) async fn create_pod(
    pool: &PgPool,
    kube: &Kube,
    slots: usize,
    pod: &Value,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('obleth-chat-workspace-slots'))")
        .execute(&mut *tx)
        .await?;
    let name = pod.pointer("/metadata/name").unwrap_or(&Value::Null);
    let pods = kube
        .list("pods", "app.kubernetes.io/managed-by=obleth-chat")
        .await?;
    if to_create(&pods, name, slots)? {
        kube.create("pods", pod).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Whether the pod `name` is still to be created, given Chat's pods: not when it is
/// already there, and an error when `slots` others run. Several chats of one person
/// start their pod at once, and the cluster counts each create against the quota
/// before it finds the name taken, so asking again could fill the quota for a moment
/// and turn the others away.
fn to_create(pods: &[Value], name: &Value, slots: usize) -> Result<bool> {
    if pods
        .iter()
        .any(|pod| pod.pointer("/metadata/name") == Some(name))
    {
        return Ok(false);
    }
    let running = pods
        .iter()
        .filter(|pod| !matches!(pod_state(pod), PodState::Finished | PodState::Deleting))
        .count();
    if running >= slots {
        bail!("{SLOTS_FULL}");
    }
    Ok(true)
}

pub(crate) enum PodState {
    Ready(String),
    Pending,
    Finished,
    Deleting,
}

pub(crate) fn pod_state(pod: &Value) -> PodState {
    if pod.pointer("/metadata/deletionTimestamp").is_some() {
        return PodState::Deleting;
    }
    match pod.pointer("/status/phase").and_then(Value::as_str) {
        Some("Succeeded" | "Failed") => PodState::Finished,
        Some("Running") => {
            let ready = pod
                .pointer("/status/containerStatuses/0/ready")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match pod.pointer("/status/podIP").and_then(Value::as_str) {
                Some(ip) if ready => PodState::Ready(ip.to_owned()),
                _ => PodState::Pending,
            }
        }
        _ => PodState::Pending,
    }
}

/// Whether `pod` is the running workspace pod for record `slug` at `ip`.
fn serves(pod: &Value, slug: &str, ip: &str) -> bool {
    let text = |pointer: &str| pod.pointer(pointer).and_then(Value::as_str);
    let label = |key: &str| {
        pod.pointer("/metadata/labels")
            .and_then(|labels| labels.get(key))
            .and_then(Value::as_str)
    };
    pod.pointer("/metadata/deletionTimestamp").is_none()
        && text("/metadata/name") == Some(pod_name(slug).as_str())
        && label("app.kubernetes.io/managed-by") == Some("obleth-chat")
        && label("obleth.io/pod") == Some(slug)
        && label("obleth.io/browser").is_none()
        && text("/status/phase") == Some("Running")
        && text("/status/podIP") == Some(ip)
}

pub(crate) fn waiting_reason(pod: &Value) -> String {
    pod.pointer("/status/containerStatuses/0/state/waiting/reason")
        .or_else(|| pod.pointer("/status/containerStatuses/0/state/terminated/reason"))
        .or_else(|| pod.pointer("/status/reason"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(80)
        .collect()
}

async fn manager(
    s: &AppState,
    headers: &HeaderMap,
    mutation: bool,
) -> Result<(Sandboxes, Identity), ApiError> {
    let user = s.auth.require(headers, mutation).await?;
    let sandboxes = s.sandboxes.clone().ok_or_else(not_enabled)?;
    if !sandboxes.allowed(&user) {
        return Err(ApiError::denied(
            "Workspaces are available to administrators",
        ));
    }
    Ok((sandboxes, user))
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/workspaces", get(list))
        .route("/api/workspaces/usage", get(usage))
        .route(
            "/api/conversations/{id}/workspace",
            get(status).post(create).delete(remove),
        )
        .route(
            "/api/conversations/{id}/workspace/preview",
            post(preview_link),
        )
        .route("/api/previews/{slug}", post(address_link))
        .route("/api/conversations/{id}/workspace/files", get(files))
        .route("/api/conversations/{id}/workspace/file", get(file))
        .route("/api/conversations/{id}/workspace/download", get(download))
        .route("/api/conversations/{id}/workspace/raw", get(raw))
        .route(
            "/api/conversations/{id}/workspace/checkpoints/{sha}/restore",
            post(restore_checkpoint),
        )
        .route(
            "/api/conversations/{id}/workspace/terminal",
            get(terminal::open),
        )
        .route(
            "/api/conversations/{id}/workspace/console",
            post(console::append_route).delete(console::clear_route),
        )
        .with_state(state)
}

async fn status(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    Ok(Json(json!({
        "workspace": sandboxes.get(user.id, id).await?,
        "diskLimit": sandboxes.config().disk_limit,
    })))
}

async fn list(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let projects: Vec<Value> = sandboxes
        .list(user.id)
        .await?
        .into_iter()
        .map(|(project, title)| {
            let mut value = json!(project);
            value["title"] = json!(title);
            value
        })
        .collect();
    Ok(Json(json!({
        "workspaces": projects,
        "diskLimit": sandboxes.config().disk_limit,
    })))
}

/// The person's own workspace pod now: whether it runs, the CPU and memory it uses
/// against what it may, the disk its files take, when it sleeps if left alone, and
/// how long an unused volume is kept where that is limited. Numbers are missing when the pod is not running or the cluster keeps no metrics.
async fn usage(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let config = sandboxes.config();
    let pod: Option<(String, String, chrono::DateTime<chrono::Utc>, Option<i64>)> = sqlx::query_as(
        "SELECT slug, status, last_used_at, disk_bytes FROM sandbox_pods WHERE owner_id = $1",
    )
    .bind(user.id)
    .fetch_optional(&s.store.pool)
    .await?;
    let limits = json!({
        "cpuMillis": kube::cpu_millis(&config.cpu_limit),
        "memoryBytes": quantity_bytes(&config.memory_limit),
        "diskBytes": config.disk_limit,
    });
    let idle_minutes = config.idle.as_secs() / 60;
    // Null unless an administrator set a time after which an unused volume is deleted.
    let retention_minutes = config.retention.map(|r| r.as_secs() / 60);
    let Some((slug, status, last_used, disk)) = pod else {
        return Ok(Json(json!({
            "status": "none",
            "limits": limits,
            "idleMinutes": idle_minutes,
            "retentionMinutes": retention_minutes,
        })));
    };
    let running = status == "running";
    let used = if running {
        sandboxes.usage_of(&pod_name(&slug)).await
    } else {
        None
    };
    Ok(Json(json!({
        "status": status,
        "cpuMillis": used.map(|u| u.0),
        "memoryBytes": used.map(|u| u.1),
        "diskBytes": disk,
        "limits": limits,
        "idleMinutes": idle_minutes,
        "retentionMinutes": retention_minutes,
        "lastUsedAt": last_used,
        "stopsAt": running.then(|| last_used + chrono::Duration::from_std(config.idle).unwrap_or_default()),
    })))
}

async fn create(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let existed = sandboxes.get(user.id, id).await?.is_some();
    let mut sandbox = sandboxes.create(user.id, id).await?;
    // A project chat's new workspace starts with the project's code.
    if !existed {
        match crate::code::seed(&s.store.pool, &sandboxes, &user, id, &sandbox).await {
            Ok(Some(running)) => {
                let started = running.clone();
                let sb = sandboxes.clone();
                tokio::spawn(async move {
                    if let Err(error) = tools::ensure_dev_server(&sb, &started).await {
                        tracing::warn!("could not start the workspace server: {error}");
                    }
                });
                sandbox = running;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(chat=%id, "could not put the project's code in the workspace: {}", error.1)
            }
        }
    }
    Ok(Json(json!({"workspace":sandbox})))
}

async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let sandbox = sandboxes
        .get(user.id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    sandboxes.destroy(&sandbox).await.map_err(|error| {
        tracing::warn!("could not delete workspace: {error:#}");
        ApiError::upstream("The workspace could not be deleted. Try again.")
    })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PreviewQuery {
    /// A page to open instead of the home page, such as /about.html.
    #[serde(default)]
    path: String,
    /// The page's query string, without its `?`, as a shared address carried it.
    #[serde(default)]
    query: String,
}

/// The owner's preview of a chat's workspace, for the chat's preview pane.
async fn preview_link(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<PreviewQuery>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let sandbox = sandboxes
        .get(user.id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(
        preview_ticket(&s, &sandboxes, &sandbox, &user, &headers, &q).await?,
    ))
}

/// A preview by its address, for its owner or anyone its app is shared with: what a
/// preview's link and a shared chat's Open preview go through. Readers need no
/// workspace of their own. An asleep workspace is woken, since it was shared to be seen.
async fn address_link(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<PreviewQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let sandboxes = s.sandboxes.clone().ok_or_else(not_enabled)?;
    let sandbox = sandboxes
        .viewable(&slug, user.id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, preview::NOT_VIEWABLE))?;
    // A start that found no free slot is tried again: slots free up as others sleep.
    let no_slot =
        sandbox.status == "error" && sandbox.error_message.as_deref() == Some(SLOTS_TAKEN);
    if no_slot {
        let tried = sandboxes.started_at(&sandbox).await?;
        if tried.is_some_and(|at| Utc::now() - at < SLOTS_RETRY) {
            return Err(ApiError::unavailable(SLOTS_TAKEN));
        }
    } else if sandbox.status == "error" {
        return Err(ApiError::upstream(
            "The workspace behind this preview could not start. Its owner can open it from their chat.",
        ));
    }
    if no_slot || sandbox.status == "stopped" {
        if user.id != sandbox.owner_id && !sandboxes.may_wake(&sandbox, user.id) {
            return Err(ApiError::too_many(
                "You have opened several sleeping apps lately, and they still hold their workspaces. Try again when some have gone back to sleep.",
            ));
        }
        sandboxes.wake(&sandbox);
    }
    Ok(Json(
        preview_ticket(&s, &sandboxes, &sandbox, &user, &headers, &q).await?,
    ))
}

/// A one-minute ticket that opens the workspace's preview at `page` for this sign-in,
/// and whether the preview has something to show yet.
async fn preview_ticket(
    s: &AppState,
    sandboxes: &Sandboxes,
    sandbox: &Sandbox,
    user: &Identity,
    headers: &HeaderMap,
    page: &PreviewQuery,
) -> Result<Value, ApiError> {
    let origin = sandboxes.preview_origin(sandbox).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "Previews are not set up on this server",
        )
    })?;
    // Bring the dev server back if it stopped, for example after the pod slept.
    let mut serving = false;
    // Nothing runs and nothing is starting, so there is nothing to wait for.
    let mut idle = false;
    if sandbox.status == "running" {
        match tools::ensure_dev_server(sandboxes, sandbox).await {
            Ok(Some(server)) => serving = server.answering,
            Ok(None) => idle = true,
            Err(error) => {
                tracing::warn!("could not restart the workspace server: {error}");
                // The pod may only not have answered; what is on record still shows. A
                // start that failed left nothing there.
                serving = sandboxes.preview_port(sandbox).await?.is_some();
                idle = !serving;
            }
        }
    }
    // What answers now may be a server that runs code, which only its owner may open.
    if user.id != sandbox.owner_id {
        let not_viewable = || ApiError::new(StatusCode::NOT_FOUND, preview::NOT_VIEWABLE);
        let current = sandboxes
            .viewable(&sandbox.slug, user.id)
            .await?
            .ok_or_else(not_viewable)?;
        tools::check_shared(sandboxes, &current)
            .await
            .map_err(ApiError::upstream)?;
        sandboxes
            .viewable(&sandbox.slug, user.id)
            .await?
            .ok_or_else(not_viewable)?;
    }
    // The ticket, and the preview access it opens, last only as long as this sign-in.
    let session = s
        .auth
        .session_id(headers)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    let grant = preview::Grant {
        user: user.id,
        session,
    };
    let ticket = preview::sign(
        sandboxes.key().await?,
        preview::ENTER,
        &sandbox.slug,
        grant,
        60,
    );
    // The page redeems the ticket at `enter` itself, then opens `url`.
    let page = preview::address(&page.path, &page.query);
    Ok(json!({
        "enter": format!("{origin}/__obleth/enter"),
        "ticket": ticket,
        "url": format!("{origin}{page}"),
        "origin": origin,
        "running": serving,
        "idle": idle,
    }))
}

#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    path: String,
}

async fn running(sandboxes: &Sandboxes, user: &Identity, id: Uuid) -> Result<Sandbox, ApiError> {
    let sandbox = sandboxes
        .get(user.id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if sandbox.status != "running" {
        return Err(ApiError::conflict("The workspace is not running"));
    }
    Ok(sandbox)
}

async fn files(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let sandbox = running(&sandboxes, &user, id).await?;
    let entries = tools::list_entries(&sandboxes, &sandbox, &q.path)
        .await
        .map_err(ApiError::upstream)?;
    Ok(Json(json!({"entries":entries})))
}

async fn file(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let sandbox = running(&sandboxes, &user, id).await?;
    let (content, truncated) = tools::read_text(&sandboxes, &sandbox, &q.path, 200_000)
        .await
        .map_err(ApiError::upstream)?;
    Ok(Json(
        json!({"path":q.path,"content":content,"truncated":truncated}),
    ))
}

/// The project as a zip, without dependencies or build output; or, with `path`
/// parameters, only those files and folders: one file comes as itself, anything
/// more as a zip that keeps each at its place in the project. A GET never wakes an
/// asleep workspace; opening the workspace does.
async fn download(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Result<Response, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let sandbox = sandboxes
        .get(user.id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let picked: Vec<String> =
        url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
            .filter(|(key, value)| key == "path" && !value.trim().is_empty())
            .map(|(_, value)| value.into_owned())
            .collect();
    if picked.len() > tools::ARCHIVE_PICKS {
        return Err(ApiError::bad(format!(
            "Pick up to {} files and folders at a time; a folder counts as one.",
            tools::ARCHIVE_PICKS
        )));
    }
    let not_running = |status: &str| {
        let message = match status {
            "starting" => "The workspace is starting. Download the project once it runs.",
            "error" => "The workspace could not start. Open it to see why, then try again.",
            _ => "The workspace is asleep. Open it first, then download the project.",
        };
        ApiError::conflict(message)
    };
    if sandbox.status != "running" {
        return Err(not_running(&sandbox.status));
    }
    if !sandboxes.confirm_pod(&sandbox).await? {
        return Err(not_running("stopped"));
    }
    let attachment = |name: String, kind: &str, body: Vec<u8>| {
        (
            [
                (header::CONTENT_TYPE, kind.to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
                (header::CACHE_CONTROL, "no-store".to_owned()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            ],
            body,
        )
            .into_response()
    };
    // One file comes as itself. A folder is not a file to read, and is zipped below.
    if let [one] = picked.as_slice() {
        if let Ok((bytes, truncated)) =
            tools::read_bytes(&sandboxes, &sandbox, one, tools::ARCHIVE_LIMIT).await
        {
            if truncated {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "This file is larger than 64 MB. Use the terminal to move it.",
                ));
            }
            return Ok(attachment(
                file_name(one),
                "application/octet-stream",
                bytes,
            ));
        }
    }
    let title: String = sqlx::query_scalar("SELECT title FROM conversations WHERE id=$1")
        .bind(id)
        .fetch_one(&sandboxes.inner.pool)
        .await?;
    let archive = tools::archive(&sandboxes, &sandbox, &picked)
        .await
        .map_err(|e| {
            let status = match e.contains("any more") {
                true => StatusCode::NOT_FOUND,
                false if e.contains("larger than") => StatusCode::PAYLOAD_TOO_LARGE,
                false => StatusCode::BAD_GATEWAY,
            };
            ApiError::new(status, e)
        })?;
    let name = match picked.is_empty() {
        true => format!("{}.zip", file_stem(&title)),
        false => format!("{}-files.zip", file_stem(&title)),
    };
    Ok(attachment(name, "application/zip", archive))
}

/// A safe download name from a file's path: its last part, with anything a header
/// or a file system might trip on replaced.
fn file_name(path: &str) -> String {
    let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let name: String = last
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || "._- ()+".contains(c) => c,
            _ => '_',
        })
        .take(120)
        .collect();
    match name.trim_matches([' ', '.']).is_empty() {
        true => "file".into(),
        false => name,
    }
}

/// Puts the project back as it was at one of its checkpoints. Not while a reply works
/// in it.
async fn restore_checkpoint(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, sha)): Path<(Uuid, String)>,
) -> Result<Json<Value>, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, true).await?;
    let sandbox = sandboxes
        .get(user.id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let busy: bool =
        sqlx::query_scalar("SELECT active_generation IS NOT NULL FROM conversations WHERE id=$1")
            .bind(id)
            .fetch_one(&sandboxes.inner.pool)
            .await?;
    if busy {
        return Err(ApiError::conflict(
            "Wait for the reply to finish, or stop it, before restoring a checkpoint",
        ));
    }
    let sandbox = sandboxes
        .ensure_running(&sandbox)
        .await
        .map_err(ApiError::upstream)?;
    let before = tools::restore(&sandboxes, &sandbox, &sha)
        .await
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    Ok(Json(json!({"before": before})))
}

/// Largest file served by `raw`.
const RAW_LIMIT: usize = 10 * 1024 * 1024;

/// A workspace file's bytes for the file viewer. Raster images are shown inline;
/// anything else downloads. SVG keeps its type so the viewer's `<img>` can draw it, but
/// opened directly it downloads too. The sandbox policy keeps workspace content inert
/// on Chat's origin.
async fn raw(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let (sandboxes, user) = manager(&s, &headers, false).await?;
    let sandbox = running(&sandboxes, &user, id).await?;
    let (bytes, truncated) = tools::read_bytes(&sandboxes, &sandbox, &q.path, RAW_LIMIT)
        .await
        .map_err(ApiError::upstream)?;
    if truncated {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Files over 10 MB open from the project download",
        ));
    }
    let (content_type, disposition) = raw_type(&q.path);
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:".to_owned(),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// The type and disposition `raw` serves a workspace file with, from its name.
fn raw_type(path: &str) -> (&'static str, String) {
    let extension = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let image = match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    };
    let name = path.rsplit('/').next().unwrap_or("file");
    let disposition = match image {
        Some(mime) if mime != "image/svg+xml" => "inline".to_owned(),
        _ => format!("attachment; filename=\"{}\"", file_stem(name)),
    };
    (image.unwrap_or("application/octet-stream"), disposition)
}

/// A Kubernetes quantity such as 10Gi, 500M or 1073741824 in bytes.
pub(crate) fn quantity_bytes(quantity: &str) -> Option<u64> {
    let quantity = quantity.trim();
    let split = quantity
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(quantity.len());
    let (number, unit) = quantity.split_at(split);
    let scale: u64 = match unit {
        "" => 1,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        "K" | "k" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "T" => 1_000_000_000_000,
        _ => return None,
    };
    number.parse::<u64>().ok()?.checked_mul(scale)
}

/// A safe download name from a conversation title.
fn file_stem(title: &str) -> String {
    let mut stem = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            stem.push(c.to_ascii_lowercase());
        } else if !stem.is_empty() && !stem.ends_with('-') {
            stem.push('-');
        }
        if stem.len() >= 60 {
            break;
        }
    }
    let stem = stem.trim_end_matches('-');
    if stem.is_empty() {
        "workspace".into()
    } else {
        stem.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_files_open_in_place_only_as_raster_images() {
        assert_eq!(raw_type("out/plot.PNG"), ("image/png", "inline".into()));
        let (kind, disposition) = raw_type("out/chart.svg");
        assert_eq!(kind, "image/svg+xml");
        assert!(disposition.starts_with("attachment;"), "{disposition}");
        let (kind, disposition) = raw_type("site/index.html");
        assert_eq!(kind, "application/octet-stream");
        assert!(disposition.starts_with("attachment;"), "{disposition}");
    }

    #[test]
    fn a_full_storage_quota_is_told_apart_from_full_slots() {
        let storage = "Kubernetes refused to create persistentvolumeclaims: persistentvolumeclaims \"sbx-a\" is forbidden: exceeded quota: workspaces, requested: requests.storage=10Gi, used: requests.storage=200Gi, limited: requests.storage=200Gi";
        assert_eq!(refusal(storage), Some(Refusal::Storage));
        let count = "forbidden: exceeded quota: workspaces, requested: persistentvolumeclaims=1, used: persistentvolumeclaims=40, limited: persistentvolumeclaims=40";
        assert_eq!(refusal(count), Some(Refusal::Storage));
        assert_eq!(refusal(STORAGE_FULL), Some(Refusal::Storage));
        let pods = "pods \"sbx-a\" is forbidden: exceeded quota: workspaces, requested: pods=1,requests.ephemeral-storage=1Gi, used: pods=8, limited: pods=8";
        assert_eq!(refusal(pods), Some(Refusal::Slots));
        assert_eq!(refusal(SLOTS_FULL), Some(Refusal::Slots));
        assert_eq!(refusal("the workspace pod exited"), None);
    }

    #[test]
    fn a_pod_already_there_is_not_created_again() {
        let pod = |name: &str, phase: &str| serde_json::json!({"metadata": {"name": name}, "status": {"phase": phase}});
        let name = serde_json::json!("sbx-a");
        assert!(to_create(&[], &name, 1).unwrap());
        // Starting, running or on its way out, the pod is there: a second create
        // would only be counted against the quota.
        for phase in ["Pending", "Running", "Failed"] {
            assert!(!to_create(&[pod("sbx-a", phase)], &name, 1).unwrap());
        }
        // Its own pod holds its slot, so a full house does not turn it away.
        assert!(!to_create(
            &[pod("sbx-a", "Pending"), pod("sbx-b", "Running")],
            &name,
            1
        )
        .unwrap());
        // Others count against the slots unless they have finished.
        assert!(to_create(&[pod("sbx-b", "Succeeded")], &name, 1).unwrap());
        let full = to_create(&[pod("sbx-b", "Running")], &name, 1).unwrap_err();
        assert_eq!(full.to_string(), SLOTS_FULL);
    }

    #[tokio::test]
    async fn starts_of_one_pod_take_turns_and_leave_nothing_behind() {
        let turns = Arc::new(Turns::default());
        let inside = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let (turns, inside, most) = (turns.clone(), inside.clone(), most.clone());
                tokio::spawn(async move {
                    let _turn = turns.take("sbx-a").await;
                    let now = inside.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    most.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    inside.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                })
            })
            .collect();
        // Another pod is not held up meanwhile.
        drop(turns.take("sbx-b").await);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(most.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(turns.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_refused_volume_stands_unless_it_reads_back_usable() {
        let full = || anyhow::anyhow!("{STORAGE_FULL}");
        let made = json!({"metadata": {"name": "sbx-a"}});
        assert!(after_refusal(full(), Ok(Some(made))).is_ok());
        for read_back in [Ok(None), Err(anyhow::anyhow!("500 from the API server"))] {
            let err = after_refusal(full(), read_back).unwrap_err();
            assert_eq!(err.to_string(), STORAGE_FULL);
        }
    }

    #[test]
    fn a_volume_read_back_after_a_refusal_is_used_unless_it_is_going() {
        assert!(!usable(None));
        assert!(usable(Some(
            &serde_json::json!({"metadata":{"name":"sbx-a"}})
        )));
        assert!(!usable(Some(
            &serde_json::json!({"metadata":{"name":"sbx-a","deletionTimestamp":"2026-12-18T10:00:00Z"}})
        )));
    }

    #[test]
    fn a_volume_fits_only_where_the_quota_has_room() {
        let quota = |used: &str, claims: &str| {
            serde_json::json!({"status": {
                "hard": {"requests.storage": "200Gi", "persistentvolumeclaims": "40", "pods": "8"},
                "used": {"requests.storage": used, "persistentvolumeclaims": claims, "pods": "8"},
            }})
        };
        let ten = 10 << 30;
        assert!(volume_fits(&quota("190Gi", "19"), ten));
        assert!(!volume_fits(&quota("195Gi", "19"), ten));
        assert!(!volume_fits(&quota("10Gi", "40"), ten));
        // Full pods are no reason to refuse a volume, nor is a quota without storage.
        assert!(volume_fits(
            &serde_json::json!({"status": {"hard": {"pods": "8"}, "used": {"pods": "8"}}}),
            ten
        ));
        assert!(volume_fits(&serde_json::json!({}), ten));
    }

    #[test]
    fn storage_sizes_parse_as_bytes() {
        assert_eq!(quantity_bytes("10Gi"), Some(10 << 30));
        assert_eq!(quantity_bytes("500M"), Some(500_000_000));
        assert_eq!(quantity_bytes("2048"), Some(2048));
        assert_eq!(quantity_bytes("1.5Gi"), None);
        assert_eq!(quantity_bytes("10GB"), None);
    }

    /// The only test that sets these variables, so it can't race another.
    #[test]
    fn workspaces_need_nothing_but_a_namespace() {
        for key in [
            "OBLETH_CHAT_WORKSPACES",
            "OBLETH_CHAT_SANDBOX_IMAGE",
            "OBLETH_CHAT_SANDBOX_SLOTS",
            "OBLETH_CHAT_PREVIEW_DOMAIN",
        ] {
            env::remove_var(key);
        }
        env::set_var("OBLETH_CHAT_SANDBOX_NAMESPACE", "chat");
        let origin = Url::parse("http://localhost:8085").unwrap();
        let config = SandboxConfig::from_env(&origin).unwrap().unwrap();
        assert_eq!(config.namespace, "chat");
        assert_eq!(
            config.image,
            format!(
                "ghcr.io/thediymaker/obleth-chat/workspace:v{}",
                env!("CARGO_PKG_VERSION")
            )
        );
        assert_eq!(config.slots, 8);
        assert!(config.preview_domain.is_none());
        // Nobody's volume is deleted for not being used, unless a time is set.
        assert_eq!(config.retention, None);
        env::set_var("OBLETH_CHAT_SANDBOX_RETENTION_MINUTES", "10080");
        assert_eq!(
            SandboxConfig::from_env(&origin).unwrap().unwrap().retention,
            Some(Duration::from_secs(7 * 86_400))
        );
        env::remove_var("OBLETH_CHAT_SANDBOX_RETENTION_MINUTES");
        env::set_var("OBLETH_CHAT_SANDBOX_SLOTS", "0");
        assert!(SandboxConfig::from_env(&origin).is_err());
        env::remove_var("OBLETH_CHAT_SANDBOX_SLOTS");
        env::set_var("OBLETH_CHAT_WORKSPACES", "off");
        let Err(reason) = SandboxConfig::from_env(&origin).unwrap() else {
            panic!("workspaces should be off");
        };
        assert!(reason.contains("off"));
        env::remove_var("OBLETH_CHAT_WORKSPACES");
        env::remove_var("OBLETH_CHAT_SANDBOX_NAMESPACE");
    }

    #[test]
    fn only_the_records_own_running_pod_serves_it() {
        let slug = "abcdefgh12345678";
        let pod = json!({
            "metadata": {"name": "sbx-abcdefgh12345678", "labels": Sandboxes::labels(slug)},
            "status": {"phase": "Running", "podIP": "10.0.0.7"},
        });
        assert!(serves(&pod, slug, "10.0.0.7"));
        // Another address, another record's pod, a browser, or a pod on its way out.
        assert!(!serves(&pod, slug, "10.0.0.8"));
        assert!(!serves(&pod, "bbcdefgh12345678", "10.0.0.7"));
        let changed = |pointer: &str, value: Value| {
            let mut other = pod.clone();
            *other.pointer_mut(pointer).unwrap() = value;
            other
        };
        assert!(!serves(
            &changed("/status/phase", json!("Failed")),
            slug,
            "10.0.0.7"
        ));
        assert!(!serves(
            &changed("/metadata/name", json!("sbx-other")),
            slug,
            "10.0.0.7"
        ));
        let mut browser = pod.clone();
        browser["metadata"]["labels"]["obleth.io/browser"] = json!("x");
        assert!(!serves(&browser, slug, "10.0.0.7"));
        let mut leaving = pod.clone();
        leaving["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
        assert!(!serves(&leaving, slug, "10.0.0.7"));
    }

    #[test]
    fn a_picked_files_name_is_safe() {
        assert_eq!(file_name("src/app (v2).py"), "app (v2).py");
        assert_eq!(file_name("notes/résumé\".txt"), "r_sum__.txt");
        assert_eq!(file_name("a/b/"), "b");
        assert_eq!(file_name("../.."), "file");
        assert_eq!(file_name(""), "file");
        assert!(file_name(&"x".repeat(500)).len() == 120);
    }

    #[test]
    fn download_names_are_safe() {
        assert_eq!(
            file_stem("Build me a site for my lab's reading group"),
            "build-me-a-site-for-my-lab-s-reading-group"
        );
        assert_eq!(file_stem("\"; rm -rf /"), "rm-rf");
        assert_eq!(file_stem("…"), "workspace");
    }
}
