//! Chat's browser: one headless Chromium per person, in a pod and profile volume in
//! the workspace namespace, driven over the DevTools protocol. Each conversation with
//! the browser on has its own tab. The person watches it live beside the chat and can
//! take over, for example to sign in; while they have control the model's browser
//! tools refuse to run. The model's tools are in tools.rs, the live view in live.rs.
pub mod cdp;
pub mod live;
pub mod read;
pub mod tools;

use crate::config::env::{choice, number, text};
use crate::{
    auth::Identity,
    error::ApiError,
    sandbox::{
        create_pod, create_volume, kube::Kube, pod_state, quantity_bytes, refusal, release_image,
        waiting_reason, PodState, Refusal, SandboxConfig, Turns, START_OVERDUE,
    },
    AppState,
};
use anyhow::{bail, Context, Result};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use cdp::Cdp;
use chrono::{DateTime, Utc};
use rand::{distributions::Alphanumeric, Rng};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Where Chromium serves DevTools for Chat inside the pod.
const PORT: u16 = 9222;
/// The page size the model's tab gets, in CSS pixels.
pub const VIEWPORT: (u32, u32) = (1280, 800);

#[derive(Clone)]
pub struct BrowserConfig {
    pub image: String,
    pub cpu_limit: String,
    pub memory_limit: String,
    pub storage: String,
    pub idle: Duration,
}

impl BrowserConfig {
    /// The browser comes with workspaces unless OBLETH_CHAT_BROWSER=off. Its image
    /// defaults to this release's.
    pub fn from_env() -> Result<Option<Self>> {
        if !choice("OBLETH_CHAT_BROWSER", &[("on", true), ("off", false)])?.unwrap_or(true) {
            return Ok(None);
        }
        let image = text("OBLETH_CHAT_BROWSER_IMAGE").unwrap_or_else(|| release_image("browser"));
        let storage = text("OBLETH_CHAT_BROWSER_STORAGE").unwrap_or_else(|| "1Gi".into());
        quantity_bytes(&storage)
            .context("OBLETH_CHAT_BROWSER_STORAGE must be a size such as 1Gi")?;
        let minutes = number("OBLETH_CHAT_BROWSER_IDLE_MINUTES", 5..=24 * 60)?.unwrap_or(15);
        Ok(Some(Self {
            image,
            cpu_limit: text("OBLETH_CHAT_BROWSER_CPU").unwrap_or_else(|| "1".into()),
            memory_limit: text("OBLETH_CHAT_BROWSER_MEMORY").unwrap_or_else(|| "1Gi".into()),
            storage,
            idle: Duration::from_secs(minutes * 60),
        }))
    }
}

/// A person's browser: its pod, profile volume and settings.
#[derive(Clone, Debug, FromRow)]
pub struct Browser {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub slug: String,
    pub status: String,
    pub pod_ip: Option<String>,
    pub error_message: Option<String>,
    pub search_engine: String,
    pub last_used_at: DateTime<Utc>,
}

/// A conversation's tab in its owner's browser.
#[derive(Clone, Debug, FromRow)]
pub struct Tab {
    pub conversation_id: Uuid,
    pub browser_id: Uuid,
    pub target_id: Option<String>,
    pub controller: String,
    pub url: String,
    pub title: String,
}

/// A tab ready for commands: a DevTools connection and a session on its page.
pub struct Page {
    pub cdp: Cdp,
    pub session: String,
    pub target: String,
    pub browser: Browser,
    pub tab: Tab,
}

pub(crate) fn pod_name(slug: &str) -> String {
    format!("brw-{slug}")
}

const BROWSER: &str =
    "SELECT id,owner_id,slug,status,pod_ip,error_message,search_engine,last_used_at FROM browsers";
const TAB: &str =
    "SELECT conversation_id,browser_id,target_id,controller,url,title FROM browser_tabs";

#[derive(Clone)]
pub struct Browsers {
    inner: Arc<Inner>,
}
struct Inner {
    config: BrowserConfig,
    sandbox: SandboxConfig,
    kube: Kube,
    pool: PgPool,
    http: reqwest::Client,
    /// host:port of a browser to use instead of pods, for tests.
    fixed: Option<String>,
    /// One start at a time per browser: requests meanwhile wait, then find it running.
    starts: Turns,
}

impl Browsers {
    pub fn new(config: BrowserConfig, sandbox: SandboxConfig, pool: PgPool) -> Result<Self> {
        let kube = Kube::from_env(sandbox.namespace.clone())?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        let fixed = text("OBLETH_CHAT_BROWSER_ADDRESS");
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                sandbox,
                kube,
                pool,
                http,
                fixed,
                starts: Turns::default(),
            }),
        })
    }
    pub fn config(&self) -> &BrowserConfig {
        &self.inner.config
    }
    pub fn chat_origin(&self) -> &str {
        &self.inner.sandbox.chat_origin
    }
    pub fn allowed(&self, user: &Identity) -> bool {
        self.inner.sandbox.everyone || user.is_admin()
    }
    pub fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    /// Whether the conversation has the browser turned on.
    pub async fn is_on(&self, owner: Uuid, conversation: Uuid) -> bool {
        sqlx::query_scalar("SELECT browser FROM conversations WHERE id=$1 AND owner_id=$2")
            .bind(conversation)
            .bind(owner)
            .fetch_optional(&self.inner.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }
    pub async fn set_on(&self, owner: Uuid, conversation: Uuid, on: bool) -> Result<(), ApiError> {
        let updated =
            sqlx::query("UPDATE conversations SET browser=$3 WHERE id=$1 AND owner_id=$2")
                .bind(conversation)
                .bind(owner)
                .bind(on)
                .execute(&self.inner.pool)
                .await?;
        if updated.rows_affected() == 0 {
            return Err(ApiError::not_found());
        }
        Ok(())
    }

    async fn record(&self, owner: Uuid) -> Result<Browser, ApiError> {
        let pool = &self.inner.pool;
        sqlx::query("INSERT INTO browsers(id,owner_id,slug) VALUES($1,$2,$3) ON CONFLICT (owner_id) DO NOTHING")
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(new_slug())
            .execute(pool)
            .await?;
        Ok(sqlx::query_as::<_, Browser>(sqlx::AssertSqlSafe(format!(
            "{BROWSER} WHERE owner_id=$1"
        )))
        .bind(owner)
        .fetch_one(pool)
        .await?)
    }
    pub async fn get(&self, owner: Uuid) -> Result<Option<Browser>, ApiError> {
        Ok(sqlx::query_as::<_, Browser>(sqlx::AssertSqlSafe(format!(
            "{BROWSER} WHERE owner_id=$1"
        )))
        .bind(owner)
        .fetch_optional(&self.inner.pool)
        .await?)
    }
    pub async fn get_tab(&self, owner: Uuid, conversation: Uuid) -> Result<Option<Tab>, ApiError> {
        Ok(sqlx::query_as::<_, Tab>(sqlx::AssertSqlSafe(format!(
            "{TAB} WHERE conversation_id=$1 AND browser_id=(SELECT id FROM browsers WHERE owner_id=$2)"
        )))
        .bind(conversation)
        .bind(owner)
        .fetch_optional(&self.inner.pool)
        .await?)
    }
    /// The owner's browser record and the conversation's tab record, created as needed.
    pub async fn tab(&self, owner: Uuid, conversation: Uuid) -> Result<(Browser, Tab), ApiError> {
        let browser = self.record(owner).await?;
        sqlx::query("INSERT INTO browser_tabs(conversation_id,browser_id) SELECT $1,$2 WHERE EXISTS (SELECT 1 FROM conversations WHERE id=$1 AND owner_id=$3) ON CONFLICT (conversation_id) DO NOTHING")
            .bind(conversation)
            .bind(browser.id)
            .bind(owner)
            .execute(&self.inner.pool)
            .await?;
        let tab = self
            .get_tab(owner, conversation)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((browser, tab))
    }

    pub async fn set_controller(
        &self,
        owner: Uuid,
        conversation: Uuid,
        controller: &str,
    ) -> Result<(), ApiError> {
        let (_, tab) = self.tab(owner, conversation).await?;
        sqlx::query(
            "UPDATE browser_tabs SET controller=$2,updated_at=NOW() WHERE conversation_id=$1",
        )
        .bind(tab.conversation_id)
        .bind(controller)
        .execute(&self.inner.pool)
        .await?;
        Ok(())
    }
    pub async fn save_location(&self, conversation: Uuid, url: &str, title: &str) {
        let url: String = url.chars().take(2000).collect();
        let title: String = title.chars().take(300).collect();
        let _ = sqlx::query(
            "UPDATE browser_tabs SET url=$2,title=$3,updated_at=NOW() WHERE conversation_id=$1",
        )
        .bind(conversation)
        .bind(url)
        .bind(title)
        .execute(&self.inner.pool)
        .await;
    }
    pub async fn touch(&self, browser: Uuid) {
        let _ = sqlx::query("UPDATE browsers SET last_used_at=NOW() WHERE id=$1 AND last_used_at<NOW()-INTERVAL '20 seconds'")
            .bind(browser)
            .execute(&self.inner.pool)
            .await;
    }

    /// The browser's DevTools address, starting its pod when needed.
    pub async fn ensure_running(&self, browser: &Browser) -> Result<String, String> {
        let pool = &self.inner.pool;
        if let Some(fixed) = &self.inner.fixed {
            let _ =
                sqlx::query("UPDATE browsers SET status='running',last_used_at=NOW() WHERE id=$1")
                    .bind(browser.id)
                    .execute(pool)
                    .await;
            return Ok(fixed.clone());
        }
        let _turn = self.inner.starts.take(&browser.slug).await;
        match self.start(browser).await {
            Ok(ip) => {
                let _ = sqlx::query("UPDATE browsers SET status='running',pod_ip=$2,error_message=NULL,last_used_at=NOW() WHERE id=$1")
                    .bind(browser.id)
                    .bind(&ip)
                    .execute(pool)
                    .await;
                Ok(format!("{ip}:{PORT}"))
            }
            Err(error) => {
                let message: String = format!("{error:#}").chars().take(500).collect();
                tracing::warn!(browser=%browser.id, "browser did not start: {message}");
                let message = match refusal(&message) {
                    Some(Refusal::Storage) => "There is no storage left for a browser profile. This will not clear by waiting: an administrator needs to raise the storage quota or remove volumes nobody needs.".into(),
                    Some(Refusal::Slots) => "All browser and workspace slots are in use right now. Try again in a few minutes.".into(),
                    None => message,
                };
                let _ =
                    sqlx::query("UPDATE browsers SET status='error',error_message=$2 WHERE id=$1")
                        .bind(browser.id)
                        .bind(&message)
                        .execute(pool)
                        .await;
                Err(format!("The browser could not start: {message}"))
            }
        }
    }

    async fn start(&self, browser: &Browser) -> Result<String> {
        let kube = &self.inner.kube;
        let name = pod_name(&browser.slug);
        if let Some(pod) = kube.get("pods", &name).await? {
            match pod_state(&pod) {
                PodState::Ready(ip) => return Ok(ip),
                PodState::Finished | PodState::Deleting => {
                    kube.delete("pods", &name).await?;
                    for _ in 0..60 {
                        if kube.get("pods", &name).await?.is_none() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                PodState::Pending => {}
            }
        }
        // The idle sweep stops 'starting' browsers not used for a while; a browser
        // last used hours ago would otherwise be stopped while its pod starts.
        // A record the retention released meanwhile is not started: its profile is being
        // deleted, and a new one would be deleted with it.
        let starting = sqlx::query("UPDATE browsers SET status='starting',error_message=NULL,starting_since=NOW(),last_used_at=NOW() WHERE id=$1")
            .bind(browser.id)
            .execute(&self.inner.pool)
            .await?
            .rows_affected();
        if starting == 0 {
            bail!("the browser profile was removed for being unused. Try again");
        }
        create_volume(kube, &self.volume_manifest(&browser.slug)).await?;
        create_pod(
            &self.inner.pool,
            kube,
            self.inner.sandbox.slots,
            &self.pod_manifest(&browser.slug),
        )
        .await?;
        for _ in 0..120 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(pod) = kube.get("pods", &name).await? else {
                bail!("the browser pod disappeared while starting");
            };
            match pod_state(&pod) {
                PodState::Ready(ip) => return Ok(ip),
                PodState::Finished => bail!("the browser exited: {}", waiting_reason(&pod)),
                _ => {
                    let reason = waiting_reason(&pod);
                    if matches!(
                        reason.as_str(),
                        "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName"
                    ) {
                        bail!("the browser image could not start ({reason})");
                    }
                }
            }
        }
        bail!("the browser was not ready after two minutes")
    }

    /// Workspace labels, so the namespace's network policies apply (only Chat may
    /// connect; public HTTP(S) only out), plus obleth.io/browser, which keeps the
    /// workspace reconciler's hands off.
    fn labels(slug: &str) -> Value {
        json!({"app.kubernetes.io/managed-by":"obleth-chat","app.kubernetes.io/name":"obleth-sandbox","obleth.io/browser":slug})
    }

    fn volume_manifest(&self, slug: &str) -> Value {
        let mut spec = json!({"accessModes":["ReadWriteOnce"],"resources":{"requests":{"storage":self.inner.config.storage}}});
        if let Some(class) = &self.inner.sandbox.storage_class {
            spec["storageClassName"] = json!(class);
        }
        json!({"apiVersion":"v1","kind":"PersistentVolumeClaim","metadata":{"name":pod_name(slug),"labels":Self::labels(slug)},"spec":spec})
    }

    /// The restricted Pod Security profile, as for workspaces.
    fn pod_manifest(&self, slug: &str) -> Value {
        let c = &self.inner.config;
        let mut spec = json!({
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "hostname": "browser",
            "restartPolicy": "Always",
            // Long enough for Chromium to write the profile when asked to stop.
            "terminationGracePeriodSeconds": 15,
            "securityContext": {"runAsNonRoot":true,"runAsUser":1000,"runAsGroup":1000,"fsGroup":1000,"seccompProfile":{"type":"RuntimeDefault"}},
            "containers": [{
                "name": "browser",
                "image": c.image,
                "imagePullPolicy": "IfNotPresent",
                "ports": [{"containerPort": PORT}],
                "readinessProbe": {"exec":{"command":["curl","-fsS","-o","/dev/null","http://127.0.0.1:9222/json/version"]},"periodSeconds":2,"timeoutSeconds":3},
                "resources": {
                    "requests": {"cpu":"100m","memory":"256Mi","ephemeral-storage":"256Mi"},
                    "limits": {"cpu":c.cpu_limit,"memory":c.memory_limit,"ephemeral-storage":"2Gi"}
                },
                // Chromium writes only to the profile and to /tmp, where its home is.
                "securityContext": {"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"runAsNonRoot":true,"readOnlyRootFilesystem":true},
                "volumeMounts": [{"name":"profile","mountPath":"/profile"},{"name":"tmp","mountPath":"/tmp"}]
            }],
            "volumes": [
                {"name":"profile","persistentVolumeClaim":{"claimName":pod_name(slug)}},
                {"name":"tmp","emptyDir":{"sizeLimit":"1Gi"}}
            ]
        });
        if let Some(class) = &self.inner.sandbox.runtime_class {
            spec["runtimeClassName"] = json!(class);
        }
        json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":pod_name(slug),"labels":Self::labels(slug)},"spec":spec})
    }

    /// Opens the conversation's tab, starting the browser and creating the tab as
    /// needed. A tab whose page is gone (the pod restarted) is replaced.
    pub async fn open(&self, owner: Uuid, conversation: Uuid) -> Result<Page, String> {
        let (browser, mut tab) = self.tab(owner, conversation).await.map_err(|e| e.1)?;
        let address = self.ensure_running(&browser).await?;
        let cdp = self.connect(&address).await?;
        let fail = |error: anyhow::Error| format!("The browser failed: {error:#}");
        let targets = cdp
            .call("Target.getTargets", json!({}), None)
            .await
            .map_err(fail)?;
        let exists = |id: &str| {
            targets["targetInfos"].as_array().is_some_and(|all| {
                all.iter()
                    .any(|t| t["targetId"] == id && t["type"] == "page")
            })
        };
        let target = match tab.target_id.as_deref().filter(|id| exists(id)) {
            Some(id) => id.to_owned(),
            None => {
                let created = cdp
                    .call("Target.createTarget", json!({"url":"about:blank"}), None)
                    .await
                    .map_err(fail)?;
                let id = created["targetId"]
                    .as_str()
                    .ok_or("The browser did not open a tab")?
                    .to_owned();
                // The live view and a tool can open the tab at the same moment: the
                // first to record its tab wins and the other closes its own.
                let claimed = sqlx::query("UPDATE browser_tabs SET target_id=$2,url='',title='',updated_at=NOW() WHERE conversation_id=$1 AND target_id IS NOT DISTINCT FROM $3")
                    .bind(conversation)
                    .bind(&id)
                    .bind(&tab.target_id)
                    .execute(&self.inner.pool)
                    .await
                    .map_err(|e| format!("The browser failed: {e}"))?
                    .rows_affected()
                    == 1;
                if claimed {
                    tab.url.clear();
                    tab.title.clear();
                    id
                } else {
                    let _ = cdp
                        .call("Target.closeTarget", json!({"targetId":id}), None)
                        .await;
                    let winner = self
                        .get_tab(owner, conversation)
                        .await
                        .map_err(|e| e.1)?
                        .and_then(|t| t.target_id)
                        .ok_or("The browser tab could not open. Try again.")?;
                    tab.url.clear();
                    tab.title.clear();
                    winner
                }
            }
        };
        tab.target_id = Some(target.clone());
        let session = cdp.attach(&target).await.map_err(fail)?;
        // Pages in background tabs keep running as if focused.
        let _ = cdp
            .call(
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled":true}),
                Some(&session),
            )
            .await;
        self.touch(browser.id).await;
        Ok(Page {
            cdp,
            session,
            target,
            browser,
            tab,
        })
    }

    /// A DevTools connection to the browser at `address`, which keeps no downloads.
    async fn connect(&self, address: &str) -> Result<Cdp, String> {
        let mut connected = None;
        for attempt in 0..5 {
            match Cdp::connect(&self.inner.http, address).await {
                Ok(cdp) => {
                    connected = Some(cdp);
                    break;
                }
                Err(error) if attempt == 4 => {
                    tracing::warn!("could not reach the browser: {error:#}");
                }
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
        let cdp = connected.ok_or("The browser is not answering. Try again in a moment.")?;
        // Downloads are not kept yet.
        let _ = cdp
            .call(
                "Browser.setDownloadBehavior",
                json!({"behavior":"deny"}),
                None,
            )
            .await;
        Ok(cdp)
    }

    /// A tab of its own in the person's browser, starting it when needed, for work no
    /// chat watches. The caller closes it with `close_scratch`.
    pub(crate) async fn scratch(&self, owner: Uuid) -> Result<(Cdp, String, String), String> {
        let browser = self.record(owner).await.map_err(|e| e.1)?;
        let address = self.ensure_running(&browser).await?;
        let cdp = self.connect(&address).await?;
        let fail = |error: anyhow::Error| format!("The browser failed: {error:#}");
        let created = cdp
            .call("Target.createTarget", json!({"url":"about:blank"}), None)
            .await
            .map_err(fail)?;
        let target = created["targetId"]
            .as_str()
            .ok_or("The browser did not open a tab")?
            .to_owned();
        let session = match cdp.attach(&target).await {
            Ok(session) => session,
            Err(error) => {
                close_scratch(&cdp, &target).await;
                return Err(fail(error));
            }
        };
        let _ = cdp
            .call(
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled":true}),
                Some(&session),
            )
            .await;
        self.touch(browser.id).await;
        Ok((cdp, session, target))
    }

    /// A DevTools connection of its own to the person's browser, starting it when
    /// needed, for work in a browser context of its own that no chat watches (see
    /// sandbox::check). Events on it go only to its holder.
    pub(crate) async fn devtools(&self, owner: Uuid) -> Result<Cdp, String> {
        let browser = self.record(owner).await.map_err(|e| e.1)?;
        let address = self.ensure_running(&browser).await?;
        let cdp = self.connect(&address).await?;
        self.touch(browser.id).await;
        Ok(cdp)
    }

    /// Browsers that use the browser at `address` instead of pods, for tests.
    #[cfg(test)]
    pub(crate) fn fixed(pool: PgPool, address: String) -> Self {
        let sandbox = SandboxConfig {
            namespace: "test".into(),
            image: "workspace".into(),
            runtime_class: None,
            storage_class: None,
            storage: "1Gi".into(),
            disk_limit: 1 << 30,
            cpu_limit: "1".into(),
            memory_limit: "1Gi".into(),
            everyone: true,
            slots: 1,
            preview_domain: None,
            preview_suffix: String::new(),
            preview_scheme: "http".into(),
            chat_origin: "http://chat.example.org".into(),
            idle: Duration::from_secs(900),
            retention: Some(Duration::from_secs(86_400)),
        };
        let config = BrowserConfig {
            image: "browser".into(),
            cpu_limit: "1".into(),
            memory_limit: "1Gi".into(),
            storage: "1Gi".into(),
            idle: Duration::from_secs(900),
        };
        Self {
            inner: Arc::new(Inner {
                config,
                kube: Kube::unconfigured(sandbox.namespace.clone()),
                sandbox,
                pool,
                http: reqwest::Client::new(),
                fixed: Some(address),
                starts: Turns::default(),
            }),
        }
    }

    /// Stops the person's browser pod; the profile volume stays.
    pub async fn sleep(&self, browser: &Browser) -> Result<()> {
        self.inner
            .kube
            .delete("pods", &pod_name(&browser.slug))
            .await?;
        sqlx::query("UPDATE browsers SET status='stopped',pod_ip=NULL WHERE id=$1")
            .bind(browser.id)
            .execute(&self.inner.pool)
            .await?;
        Ok(())
    }

    /// Stops the owner's browser pod for an administrator; the profile stays. False when it
    /// was not running.
    pub async fn stop_owner(&self, owner: Uuid) -> Result<bool> {
        let browser = self.get(owner).await.map_err(|e| anyhow::anyhow!(e.1))?;
        match browser {
            Some(browser)
                if matches!(browser.status.as_str(), "starting" | "running" | "error") =>
            {
                self.sleep(&browser).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Releases a browser past the retention an administrator set, only while it is
    /// still unused that long and neither starting nor running, in one statement so a
    /// start begun meanwhile keeps it. Its site permissions go with it; the reconciler
    /// then removes the pod and profile, which no record names any more.
    async fn expire(&self, browser: &Browser, retention: Duration) -> Result<()> {
        let mut tx = self.inner.pool.begin().await?;
        let released = sqlx::query(
            "DELETE FROM browsers WHERE id=$1 AND last_used_at<NOW()-make_interval(secs=>$2) \
             AND status NOT IN ('starting','running')",
        )
        .bind(browser.id)
        .bind(retention.as_secs() as f64)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if released > 0 {
            sqlx::query("DELETE FROM browser_site_grants WHERE owner_id=$1")
                .bind(browser.owner_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Deletes the person's browser: pod, profile (cookies, sign-ins, history), tabs
    /// and site permissions.
    pub async fn forget(&self, browser: &Browser) -> Result<()> {
        let name = pod_name(&browser.slug);
        self.inner.kube.delete("pods", &name).await?;
        self.inner
            .kube
            .delete("persistentvolumeclaims", &name)
            .await?;
        sqlx::query("DELETE FROM browser_site_grants WHERE owner_id=$1")
            .bind(browser.owner_id)
            .execute(&self.inner.pool)
            .await?;
        sqlx::query("DELETE FROM browsers WHERE id=$1")
            .bind(browser.id)
            .execute(&self.inner.pool)
            .await?;
        Ok(())
    }

    /// Whether the person allowed form submissions on this site for good.
    pub async fn site_granted(&self, owner: Uuid, host: &str) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM browser_site_grants WHERE owner_id=$1 AND host=$2)",
        )
        .bind(owner)
        .bind(host)
        .fetch_one(&self.inner.pool)
        .await
        .unwrap_or(false)
    }

    /// One replica at a time: stop idle browsers, delete profiles unused past the
    /// workspace retention when an administrator set one, settle starts whose replica
    /// stopped before they finished, and remove pods and volumes nobody owns. A profile
    /// holds the person's saved sign-ins, so without a retention it is kept.
    async fn reconcile(&self) -> Result<()> {
        let pool = &self.inner.pool;
        let mut tx = pool.begin().await?;
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtext('obleth-chat-browser-reconcile'))",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !locked {
            return Ok(());
        }
        let kube = &self.inner.kube;
        if let Some(retention) = self.inner.sandbox.retention {
            let expired = sqlx::query_as::<_, Browser>(sqlx::AssertSqlSafe(format!(
                "{BROWSER} WHERE last_used_at<NOW()-make_interval(secs=>$1)"
            )))
            .bind(retention.as_secs() as f64)
            .fetch_all(&mut *tx)
            .await?;
            for browser in expired {
                self.expire(&browser, retention).await?;
            }
        }
        let idle = sqlx::query_as::<_, Browser>(sqlx::AssertSqlSafe(format!(
            "{BROWSER} WHERE status IN ('running','error','starting') AND last_used_at<NOW()-make_interval(secs=>$1)"
        )))
        .bind(self.inner.config.idle.as_secs() as f64)
        .fetch_all(&mut *tx)
        .await?;
        for browser in idle {
            self.sleep(&browser).await?;
        }
        let overdue = sqlx::query_as::<_, Browser>(sqlx::AssertSqlSafe(format!(
            "{BROWSER} WHERE status='starting' AND starting_since<NOW()-make_interval(secs=>$1)"
        )))
        .bind(START_OVERDUE.as_secs() as f64)
        .fetch_all(&mut *tx)
        .await?;
        for browser in overdue {
            let pod = kube.get("pods", &pod_name(&browser.slug)).await?;
            // Only a record still overdue is settled, so a start begun since is left alone.
            let ready = match pod.as_ref().map(pod_state) {
                Some(PodState::Ready(ip)) => Some(ip),
                _ => None,
            };
            let settle = sqlx::query(if ready.is_some() {
                "UPDATE browsers SET status='running',pod_ip=$3,error_message=NULL WHERE id=$1 AND status='starting' AND starting_since<NOW()-make_interval(secs=>$2)"
            } else {
                "UPDATE browsers SET status='error',error_message='Chat restarted while the browser was starting. Try again.' WHERE id=$1 AND status='starting' AND starting_since<NOW()-make_interval(secs=>$2)"
            })
            .bind(browser.id)
            .bind(START_OVERDUE.as_secs() as f64);
            match ready {
                Some(ip) => settle.bind(ip).execute(pool).await?,
                None => settle.execute(pool).await?,
            };
        }
        let mut listed = Vec::new();
        for kind in ["pods", "persistentvolumeclaims"] {
            let objects = kube
                .list(
                    kind,
                    "app.kubernetes.io/managed-by=obleth-chat,obleth.io/browser",
                )
                .await?;
            listed.push((kind, objects));
        }
        // Read after listing: a browser's record is made before its pod and volume, so
        // one the list shows is on record here, however new it is.
        let known: Vec<String> = sqlx::query_scalar("SELECT slug FROM browsers")
            .fetch_all(&mut *tx)
            .await?;
        for (kind, objects) in listed {
            for object in objects {
                let slug = object
                    .pointer("/metadata/labels/obleth.io~1browser")
                    .and_then(Value::as_str);
                let name = object.pointer("/metadata/name").and_then(Value::as_str);
                if let (Some(slug), Some(name)) = (slug, name) {
                    if !known.iter().any(|k| k == slug) {
                        kube.delete(kind, name).await?;
                    }
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn worker(self, shutdown: CancellationToken) {
        if self.inner.fixed.is_some() {
            return;
        }
        let pass = || async {
            if let Err(error) = self.reconcile().await {
                tracing::warn!("browser reconciliation failed: {error:#}");
            }
        };
        crate::worker::every(
            crate::worker::BROWSERS,
            crate::worker::Start::Now,
            shutdown,
            pass,
        )
        .await
    }
}

/// Closes a tab `Browsers::scratch` opened.
pub(crate) async fn close_scratch(cdp: &Cdp, target: &str) {
    let _ = cdp
        .call("Target.closeTarget", json!({"targetId":target}), None)
        .await;
}

/// The server is not set up for the browser.
pub(crate) fn not_enabled() -> ApiError {
    ApiError::feature_off("The browser is not enabled on this server")
}

fn new_slug() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .take(16)
        .map(char::from)
        .collect()
}

async fn manager(
    s: &AppState,
    headers: &HeaderMap,
    mutation: bool,
) -> Result<(Browsers, Identity), ApiError> {
    let user = s.auth.require(headers, mutation).await?;
    let browsers = s.browsers.clone().ok_or_else(not_enabled)?;
    if !browsers.allowed(&user) {
        return Err(ApiError::denied(
            "The browser is available to administrators",
        ));
    }
    Ok((browsers, user))
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/browser",
            get(account).put(settings).delete(forget_all),
        )
        .route("/api/browser/sleep", post(sleep_now))
        .route("/api/browser/sites/{host}", delete(forget_site))
        .route("/api/conversations/{id}/browser", get(status).put(toggle))
        .route("/api/conversations/{id}/browser/control", post(control))
        .route("/api/conversations/{id}/browser/live", get(live::open))
        .with_state(state)
}

fn tab_json(browser: Option<&Browser>, tab: Option<&Tab>, on: bool) -> Value {
    json!({
        "on": on,
        "status": browser.map_or("stopped", |b| b.status.as_str()),
        "errorMessage": browser.and_then(|b| b.error_message.as_deref()),
        "controller": tab.map_or("model", |t| t.controller.as_str()),
        "url": tab.map_or("", |t| t.url.as_str()),
        "title": tab.map_or("", |t| t.title.as_str()),
    })
}

async fn status(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (browsers, user) = manager(&s, &headers, false).await?;
    let browser = browsers.get(user.id).await?;
    let tab = browsers.get_tab(user.id, id).await?;
    let on = browsers.is_on(user.id, id).await;
    Ok(Json(tab_json(browser.as_ref(), tab.as_ref(), on)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Toggle {
    on: bool,
}

async fn toggle(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Toggle>,
) -> Result<Json<Value>, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    browsers.set_on(user.id, id, body.on).await?;
    let browser = browsers.get(user.id).await?;
    let tab = browsers.get_tab(user.id, id).await?;
    Ok(Json(tab_json(browser.as_ref(), tab.as_ref(), body.on)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    controller: String,
}

/// Take over (the person drives the tab) or hand back (the model does).
async fn control(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Control>,
) -> Result<StatusCode, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    if !matches!(body.controller.as_str(), "user" | "model") {
        return Err(ApiError::bad("Choose user or model"));
    }
    if !browsers.is_on(user.id, id).await {
        return Err(ApiError::bad("The browser is off in this chat"));
    }
    browsers
        .set_controller(user.id, id, &body.controller)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn account(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let (browsers, user) = manager(&s, &headers, false).await?;
    let browser = browsers.get(user.id).await?;
    let tabs: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT t.conversation_id,c.title,t.url,t.controller FROM browser_tabs t JOIN browsers b ON b.id=t.browser_id JOIN conversations c ON c.id=t.conversation_id WHERE b.owner_id=$1 AND c.browser ORDER BY t.updated_at DESC LIMIT 50",
    )
    .bind(user.id)
    .fetch_all(browsers.pool())
    .await?;
    let sites: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT host,created_at FROM browser_site_grants WHERE owner_id=$1 ORDER BY host",
    )
    .bind(user.id)
    .fetch_all(browsers.pool())
    .await?;
    let config = browsers.config();
    Ok(Json(json!({
        "status": browser.as_ref().map_or("stopped", |b| b.status.as_str()),
        "errorMessage": browser.as_ref().and_then(|b| b.error_message.as_deref()),
        "searchEngine": browser.as_ref().map_or("duckduckgo", |b| b.search_engine.as_str()),
        "lastUsedAt": browser.as_ref().map(|b| b.last_used_at),
        "idleMinutes": config.idle.as_secs() / 60,
        "memory": config.memory_limit,
        "tabs": tabs.into_iter().map(|(id, title, url, controller)| json!({"conversationId":id,"title":title,"url":url,"controller":controller})).collect::<Vec<_>>(),
        "sites": sites.into_iter().map(|(host, at)| json!({"host":host,"createdAt":at})).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct Settings {
    search_engine: String,
}

async fn settings(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Settings>,
) -> Result<StatusCode, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    if tools::search_url(&body.search_engine, "").is_none() {
        return Err(ApiError::bad("Choose duckduckgo, google or bing"));
    }
    let browser = browsers.record(user.id).await?;
    sqlx::query("UPDATE browsers SET search_engine=$2 WHERE id=$1")
        .bind(browser.id)
        .bind(&body.search_engine)
        .execute(browsers.pool())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sleep_now(State(s): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    if let Some(browser) = browsers.get(user.id).await? {
        browsers.sleep(&browser).await.map_err(|error| {
            tracing::warn!("could not stop a browser: {error:#}");
            ApiError::upstream("The browser could not stop")
        })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_all(State(s): State<AppState>, headers: HeaderMap) -> Result<StatusCode, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    if let Some(browser) = browsers.get(user.id).await? {
        browsers.forget(&browser).await.map_err(|error| {
            tracing::warn!("could not delete a browser: {error:#}");
            ApiError::upstream("The browser data could not be deleted")
        })?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_site(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(host): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (browsers, user) = manager(&s, &headers, true).await?;
    sqlx::query("DELETE FROM browser_site_grants WHERE owner_id=$1 AND host=$2")
        .bind(user.id)
        .bind(host)
        .execute(browsers.pool())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Records "Always on this site" when the person allows a browser submission with
/// remember; called from the approval handler.
pub async fn remember_site(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: Uuid,
    tool: &str,
) -> Result<(), sqlx::Error> {
    if let Some(host) = tool
        .strip_prefix(tools::GRANT_PREFIX)
        .filter(|host| !host.is_empty())
    {
        sqlx::query(
            "INSERT INTO browser_site_grants(owner_id,host) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(owner)
        .bind(host)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Records that a browser click or submission waits for the person's approval.
pub async fn ask(
    pool: &PgPool,
    owner: Uuid,
    conversation: Uuid,
    generation: Uuid,
    call: &str,
    host: &str,
) -> Result<(), ApiError> {
    // A site name too long to keep can be allowed once, not remembered.
    let grant = if host.is_empty() || host.len() > 110 {
        tools::GRANT_PREFIX.to_owned()
    } else {
        format!("{}{host}", tools::GRANT_PREFIX)
    };
    // A new question is always undecided, whatever an earlier call with this id got.
    sqlx::query("INSERT INTO tool_approvals(generation_id,call_id,conversation_id,owner_id,tool_name) VALUES($1,$2,$3,$4,$5) ON CONFLICT (generation_id,call_id) DO UPDATE SET decision=NULL, connection_id=NULL, tool_name=EXCLUDED.tool_name, created_at=NOW()")
        .bind(generation)
        .bind(call)
        .bind(conversation)
        .bind(owner)
        .bind(grant)
        .execute(pool)
        .await?;
    Ok(())
}

/// Step pictures are kept on the newest browser steps only, to keep replies small.
pub fn keep_recent_thumbnails(activity: &mut [Value]) {
    const KEEP: usize = 12;
    let mut seen = 0;
    for entry in activity.iter_mut().rev() {
        if let Some(fields) = entry.as_object_mut().filter(|e| e.contains_key("thumb")) {
            seen += 1;
            if seen > KEEP {
                fields.remove("thumb");
            }
        }
    }
}
