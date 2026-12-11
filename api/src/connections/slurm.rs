//! Slurm through slurmrestd with a person's own JWT, so jobs run as their account.
//! Chat uses the API version set on the cluster, or finds the newest one the server
//! offers (v0.0.45 to v0.0.40). It never lists every job on the cluster, which on a
//! large cluster is hundreds of megabytes: a person's jobs come from the accounting
//! database filtered by user, and the queue's size from the scheduler's statistics.
//! Nodes are listed at most once every 30 seconds per cluster, for everyone, and
//! people and the model get what each partition can run now, not every node.
use super::mcp::Tool;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use url::Url;

const VERSIONS: [&str; 6] = [
    "v0.0.45", "v0.0.44", "v0.0.43", "v0.0.42", "v0.0.41", "v0.0.40",
];
const TIMEOUT: Duration = Duration::from_secs(60);
/// The most Chat reads of one slurmrestd answer.
const MAX_BODY: usize = 32 * 1024 * 1024;

fn tool(
    name: &str,
    title: &str,
    description: &str,
    read_only: bool,
    properties: Value,
    required: &[&str],
) -> Tool {
    Tool {
        name: name.into(),
        title: Some(title.into()),
        description: description.into(),
        input_schema: json!({"type":"object","properties":properties,"required":required}),
        read_only,
        additive: false,
    }
}

/// The cluster's tools. `output` adds Job output, for clusters that bring job output
/// back to Chat.
pub fn tools(output: bool, files: bool) -> Vec<Tool> {
    let mut tools = vec![
        tool("cluster", "Cluster", "The Slurm cluster's partitions: idle nodes, CPUs and GPUs, time limits, and the queue's size. Name a partition to also list its nodes.", true, json!({"partition":{"type":"string","description":"Also list this partition's nodes, one line each"}}), &[]),
        tool("jobs", "Jobs", "Your running and pending Slurm jobs; with finished_days, also the ones that ended in the last days, newest first, with their exit codes. For one job, use Job details.", true, json!({"state":{"type":"string","enum":["RUNNING","PENDING"],"description":"Only jobs in this state"},"finished_days":{"type":"integer","minimum":1,"maximum":FINISHED_DAYS_MAX,"description":"Also list jobs that ended in this many past days"}}), &[]),
        tool("job", "Job details", "Details of one job: state, reason, resources, working directory and output files.", true, json!({"job_id":{"type":"integer"}}), &["job_id"]),
        tool("submit", "Submit job", "Submit a batch script as your account. Output goes to slurm-<job id>.out in the working directory unless output is set.", false, json!({
            "script":{"type":"string","description":"The batch script, starting with #!/bin/bash. #SBATCH lines are not read; use the other fields."},
            "name":{"type":"string"},
            "partition":{"type":"string","description":"Defaults to the cluster's default partition"},
            "time_limit_minutes":{"type":"integer","minimum":1},
            "cpus":{"type":"integer","minimum":1,"description":"CPUs per task"},
            "tasks":{"type":"integer","minimum":1},
            "nodes":{"type":"integer","minimum":1},
            "memory_mb":{"type":"integer","minimum":1,"description":"Memory per node"},
            "working_directory":{"type":"string","description":"Defaults to /home/<user>"},
            "output":{"type":"string","description":"Output file path, may use %j for the job id"}
        }), &["script"]),
        tool("cancel", "Cancel job", "Cancel one of your jobs.", false, json!({"job_id":{"type":"integer"}}), &["job_id"]),
    ];
    if output {
        tools.push(tool("output", "Job output", "The end of what a job you submitted from this chat printed (its output file, up to the last 1 MiB), once the job has ended. Use it instead of guessing from the state or exit code.", true, json!({"job_id":{"type":"integer"}}), &["job_id"]));
    }
    if files {
        tools.extend(super::files::tools());
    }
    tools
}

/// Where one job stands: its state, why it waits, the node it ran on and how it exited.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    pub name: String,
    pub state: String,
    pub reason: String,
    pub node: String,
    pub exit: Option<i64>,
    pub signal: Option<i64>,
    /// When it was submitted, in seconds since the epoch: a job id can come back
    /// once Slurm's ids wrap, and accounting keeps the old job under it.
    pub submitted: Option<i64>,
}
impl Standing {
    /// Held for a reason waiting will not clear: the job asks for more than its
    /// partition, QoS or account allows, or for something that does not exist.
    pub fn held_for_good(&self) -> bool {
        self.state.contains("PENDING")
            && (self.reason.starts_with("Invalid")
                || matches!(
                    self.reason.as_str(),
                    "PartitionTimeLimit"
                        | "PartitionNodeLimit"
                        | "PartitionConfig"
                        | "AccountNotAllowed"
                        | "QOSNotAllowed"
                        | "BadConstraints"
                        | "QOSMaxWallDurationPerJobLimit"
                        | "AssocMaxWallDurationPerJobLimit"
                        | "QOSMaxCpuPerJobLimit"
                        | "QOSMaxNodePerJobLimit"
                        | "QOSMaxMemoryPerJob"
                        | "QOSMinCpuNotSatisfied"
                ))
    }
    /// Waiting for a node or running: still on its way to answering.
    pub fn active(&self) -> bool {
        self.state.split(',').any(|s| {
            matches!(
                s.trim(),
                "PENDING"
                    | "RUNNING"
                    | "CONFIGURING"
                    | "COMPLETING"
                    | "REQUEUED"
                    | "RESIZING"
                    | "SUSPENDED"
                    | "STAGE_OUT"
                    | "SIGNALING"
            )
        }) || self.state.is_empty()
    }
}

pub struct Client {
    http: reqwest::Client,
    base: Url,
    user: String,
    token: String,
    version: Option<String>,
    /// Set on the cluster, so Chat uses it rather than looking for one.
    pinned: bool,
    /// What the last tool call found, as data for a card beside its text: one job
    /// (`slurm-job`) or the person's jobs (`slurm-jobs`).
    card: Option<Value>,
}

/// An API version as slurmrestd names it, such as v0.0.45.
pub fn valid_version(version: &str) -> bool {
    version
        .strip_prefix("v0.0.")
        .is_some_and(|n| (2..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A Slurm number: plain, or `{"set":true,"number":n}`; None when unset or infinite.
fn num(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::Object(o)
            if o.get("set") != Some(&json!(false)) && o.get("infinite") != Some(&json!(true)) =>
        {
            o.get("number").and_then(Value::as_i64)
        }
        _ => None,
    }
}
/// One entry of slurmrestd's `errors` as a sentence. `description` says what failed
/// ("Batch job submission failed") and `error` says why ("Requested node configuration is
/// not available"): both are kept, since the reason is what a person can act on.
fn error_text(entry: &Value) -> String {
    let part = |key: &str| {
        text(entry.get(key).unwrap_or(&Value::Null))
            .trim()
            .to_string()
    };
    let (what, why) = (part("description"), part("error"));
    // Slurm's name for an error number it has no text for
    let why = if why == "Unspecified error" || why == "No error" {
        String::new()
    } else {
        why
    };
    match (what.is_empty(), why.is_empty()) {
        (_, true) => what,
        (true, false) => why,
        (false, false) if what.to_lowercase().contains(&why.to_lowercase()) => what,
        (false, false) => format!("{what}: {why}"),
    }
}
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(","),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}
fn minutes(value: &Value) -> String {
    match num(value) {
        Some(m) if m >= 60 => format!("{}h{:02}m", m / 60, m % 60),
        Some(m) => format!("{m}m"),
        None if value.get("infinite") == Some(&json!(true)) => "unlimited".into(),
        None => "-".into(),
    }
}
fn duration(seconds: i64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{m}m{s:02}s")
    }
}

/// How long one look at a cluster's nodes and queue serves everyone. Listing every
/// node is the heaviest call the Clusters page and the Cluster tool make, and Slurm
/// answers it the same for every account.
const SHARED_FOR: Duration = Duration::from_secs(30);

/// One cluster's latest look at its nodes and queue, taken by one person at a time.
type Look = Arc<tokio::sync::Mutex<Option<Arc<Snapshot>>>>;
/// Each cluster's latest look, by the cluster's address.
static SNAPSHOTS: Mutex<BTreeMap<String, Look>> = Mutex::new(BTreeMap::new());
/// How many clusters' looks are kept before the stale ones are dropped.
const SNAPSHOTS_KEPT: usize = 64;

/// How long an account's recently ended jobs serve the Clusters page. Listing them is a
/// slow accounting query over a week, and the page asks for status every 30 s.
const RECENT_FOR: Duration = Duration::from_secs(300);
/// The most accounts' recent jobs kept at once.
const RECENT_KEPT: usize = 1024;
/// Recently ended jobs, by the cluster's address and the Slurm user, with when they
/// were listed.
type RecentKey = (String, String);
static RECENT: Mutex<BTreeMap<RecentKey, (Instant, Vec<Value>)>> = Mutex::new(BTreeMap::new());

/// A cluster's nodes and the queue's size, as one look at the scheduler saw them.
struct Snapshot {
    at: Instant,
    nodes: Vec<Node>,
    running: Option<i64>,
    pending: Option<i64>,
}

/// Node state flags that keep a node from starting jobs. `sinfo` counts these nodes
/// as "other", neither allocated nor idle.
const UNUSABLE: [&str; 11] = [
    "DOWN",
    "DRAIN",
    "FAIL",
    "FUTURE",
    "DYNAMIC_FUTURE",
    "NOT_RESPONDING",
    "MAINTENANCE",
    "INVALID",
    "INVALID_REG",
    "UNKNOWN",
    "REBOOT_ISSUED",
];

/// One node, with only what the summaries need.
struct Node {
    name: String,
    state: String,
    partitions: Vec<String>,
    /// Can start jobs: not down, drained, failing or in maintenance.
    usable: bool,
    cpus: i64,
    alloc_cpus: i64,
    memory_mb: i64,
    alloc_memory_mb: i64,
    gpus: i64,
    alloc_gpus: i64,
}

impl Node {
    fn read(n: &Value) -> Self {
        let state = text(&n["state"]);
        let partitions = match &n["partitions"] {
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Value::String(s) => s.split(',').map(str::to_owned).collect(),
            _ => vec![],
        };
        Self {
            name: text(&n["name"]),
            usable: !state.split([',', '+']).any(|flag| UNUSABLE.contains(&flag)),
            state,
            partitions,
            cpus: num(&n["cpus"]).unwrap_or(0),
            alloc_cpus: num(&n["alloc_cpus"]).unwrap_or(0),
            memory_mb: num(&n["real_memory"]).unwrap_or(0),
            alloc_memory_mb: num(&n["alloc_memory"]).unwrap_or(0),
            gpus: gpus(n["gres"].as_str().unwrap_or("")),
            alloc_gpus: gpus(n["gres_used"].as_str().unwrap_or("")),
        }
    }

    fn in_partition(&self, name: &str) -> bool {
        self.partitions.iter().any(|p| p == name)
    }
}

/// The GPUs in a node's `gres` or `gres_used`, such as `gpu:a100:4(S:0-1)` or
/// `gpu:h100:2(IDX:0-1),gpu:a30:1(IDX:N/A)`.
fn gpus(gres: &str) -> i64 {
    let mut plain = String::new();
    let mut depth = 0usize;
    for c in gres.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    plain
        .split(',')
        .filter_map(|entry| {
            let mut parts = entry.trim().split(':');
            (parts.next()? == "gpu")
                .then(|| parts.next_back().and_then(|n| n.parse().ok()).unwrap_or(1))
        })
        .sum()
}

/// What a set of nodes can run now, counted the way `sinfo` counts: idle CPUs and
/// GPUs are those free on nodes that can start jobs, and an idle node has nothing
/// running.
#[derive(Default)]
struct Capacity {
    nodes: i64,
    idle_nodes: i64,
    unusable_nodes: i64,
    cpus: i64,
    alloc_cpus: i64,
    idle_cpus: i64,
    memory_mb: i64,
    alloc_memory_mb: i64,
    gpus: i64,
    alloc_gpus: i64,
    idle_gpus: i64,
}

impl Capacity {
    fn add(&mut self, n: &Node) {
        self.nodes += 1;
        self.cpus += n.cpus;
        self.alloc_cpus += n.alloc_cpus;
        self.memory_mb += n.memory_mb;
        self.alloc_memory_mb += n.alloc_memory_mb;
        self.gpus += n.gpus;
        self.alloc_gpus += n.alloc_gpus;
        if n.usable {
            self.idle_cpus += (n.cpus - n.alloc_cpus).max(0);
            self.idle_gpus += (n.gpus - n.alloc_gpus).max(0);
            if n.alloc_cpus == 0 {
                self.idle_nodes += 1;
            }
        } else {
            self.unusable_nodes += 1;
        }
    }

    fn json(&self) -> Value {
        json!({
            "nodes": self.nodes, "idleNodes": self.idle_nodes, "unavailableNodes": self.unusable_nodes,
            "cpus": self.cpus, "allocCpus": self.alloc_cpus, "idleCpus": self.idle_cpus,
            "memoryMb": self.memory_mb, "allocMemoryMb": self.alloc_memory_mb,
            "gpus": self.gpus, "allocGpus": self.alloc_gpus, "idleGpus": self.idle_gpus,
        })
    }
}

/// One partition the person's account sees, and what its nodes can run now.
struct Partition {
    name: String,
    state: String,
    max_time: String,
    capacity: Capacity,
}

/// The partitions a person sees, all of their nodes together, and the look at the
/// cluster those come from.
struct Summary {
    partitions: Vec<Partition>,
    total: Capacity,
    snapshot: Arc<Snapshot>,
}

impl Client {
    pub fn new(
        http: reqwest::Client,
        base: Url,
        user: String,
        token: String,
        version: Option<String>,
    ) -> Self {
        let mut base = base;
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Self {
            http,
            base,
            user,
            token,
            pinned: version.is_some(),
            version,
            card: None,
        }
    }

    /// The card of the tool call just made, if it left one.
    pub fn take_card(&mut self) -> Option<Value> {
        self.card.take()
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        let url = self
            .base
            .join(path)
            .map_err(|_| "Invalid Slurm path".to_string())?;
        let mut request = self
            .http
            .request(method, url)
            .timeout(TIMEOUT)
            .header("X-SLURM-USER-NAME", &self.user)
            .header("X-SLURM-USER-TOKEN", &self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                "slurmrestd did not answer in time".to_string()
            } else {
                "Could not reach slurmrestd".to_string()
            }
        })?;
        let status = response.status().as_u16();
        let bytes = crate::http::read_capped(response, MAX_BODY)
            .await
            .map_err(|e| match e {
                crate::http::Read::Closed => "slurmrestd closed the connection".to_string(),
                crate::http::Read::TooLarge => format!(
                    "slurmrestd's answer was larger than {} MiB, so Chat did not read it",
                    MAX_BODY / 1024 / 1024
                ),
            })?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    async fn version(&mut self) -> Result<String, String> {
        if let Some(v) = &self.version {
            return Ok(v.clone());
        }
        // Only a server that has none of the versions is told so: any other answer says
        // what is wrong, such as slurmrestd being down or failing.
        let mut failed = None;
        for v in VERSIONS {
            match self
                .send(reqwest::Method::GET, &format!("slurm/{v}/ping"), None)
                .await?
            {
                // A version that refuses the token is there: the call says why.
                (200 | 401 | 403 | 511, _) => {
                    self.version = Some(v.into());
                    return Ok(v.into());
                }
                (404, _) => {}
                (status, _) => {
                    failed = Some(format!(
                        "slurmrestd answered HTTP {status} when Chat asked for its API version"
                    ))
                }
            }
        }
        Err(failed.unwrap_or_else(not_offered))
    }

    /// Calls the scheduler (slurmctld) part of the API.
    async fn call_api(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        self.request(method, "slurm", path, body).await
    }

    /// Calls the accounting (slurmdbd) part of the API.
    async fn call_db(&mut self, path: &str) -> Result<Value, String> {
        self.request(reqwest::Method::GET, "slurmdb", path, None)
            .await
    }

    async fn request(
        &mut self,
        method: reqwest::Method,
        api: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let v = self.version().await?;
        let (status, value) = self
            .send(method, &format!("{api}/{v}/{path}"), body)
            .await?;
        let errors: Vec<String> = value
            .get("errors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(error_text)
            .filter(|e| !e.is_empty())
            .collect();
        match status {
            401 | 403 | 511 => Err(format!("Slurm refused the token for {} (HTTP {status}). Create a new one with `scontrol token`.", self.user)),
            200..=299 if errors.is_empty() => Ok(value),
            _ if !errors.is_empty() => Err(format!("Slurm: {}", errors.join("; "))),
            404 if self.pinned => Err(format!("This server does not offer the Slurm REST API {v}. Change the version on the cluster, or leave it empty to find the newest one.")),
            _ => Err(format!("slurmrestd answered HTTP {status}")),
        }
    }

    /// Whether slurmrestd answers at all, for a cluster shared before anyone has a token.
    pub async fn reachable(&self) -> Result<(), String> {
        let versions = match (&self.version, self.pinned) {
            (Some(v), true) => vec![v.as_str()],
            _ => VERSIONS.to_vec(),
        };
        for v in &versions {
            match self
                .send(reqwest::Method::GET, &format!("slurm/{v}/ping"), None)
                .await?
                .0
            {
                200 | 401 | 403 | 511 => return Ok(()),
                404 => continue,
                status => {
                    return Err(format!(
                        "This does not look like slurmrestd (HTTP {status})"
                    ))
                }
            }
        }
        Err(if self.pinned {
            format!(
                "This server does not offer the Slurm REST API {}",
                versions[0]
            )
        } else {
            not_offered()
        })
    }

    /// Checks the token by listing partitions, which slurmrestd authenticates.
    pub async fn check(&mut self) -> Result<String, String> {
        self.call_api(reqwest::Method::GET, "partitions", None)
            .await?;
        Ok(self.user.clone())
    }

    pub async fn call(&mut self, tool: &str, args: &Value) -> Result<(bool, String), String> {
        self.card = None;
        match tool {
            "cluster" => self.cluster(args).await.map(|t| (true, t)),
            "jobs" => self.jobs(args).await.map(|t| (true, t)),
            "job" => self.job(args).await.map(|t| (true, t)),
            "submit" => self.submit(args, None).await.map(|(t, _)| (true, t)),
            "cancel" => {
                let id = job_id(args)?;
                self.cancel(id).await?;
                Ok((true, format!("Asked Slurm to cancel job {id}.")))
            }
            other => Err(format!("There is no Slurm tool named {other}")),
        }
    }

    async fn cluster(&mut self, args: &Value) -> Result<String, String> {
        let summary = self.summary().await?;
        let gpus = |c: &Capacity| {
            if c.gpus > 0 {
                format!(", GPUs {}/{} idle", c.idle_gpus, c.gpus)
            } else {
                String::new()
            }
        };
        let mut out = vec!["Partitions (name, state, idle nodes and CPUs of all, max time). Nodes that are down, drained or in maintenance never count as idle:".to_string()];
        for p in &summary.partitions {
            let c = &p.capacity;
            out.push(format!(
                "- {}: {}, nodes {}/{} idle, CPUs {}/{} idle{}, max {}",
                p.name,
                p.state,
                c.idle_nodes,
                c.nodes,
                c.idle_cpus,
                c.cpus,
                gpus(c),
                p.max_time
            ));
        }
        let t = &summary.total;
        let count = |n: Option<i64>| n.map_or("?".into(), |n| n.to_string());
        out.push(format!(
            "Cluster: {} nodes ({} idle, {} down, drained or in maintenance), CPUs {}/{} idle{}, memory {}/{} MB in use. Queue: {} running, {} pending.",
            t.nodes,
            t.idle_nodes,
            t.unusable_nodes,
            t.idle_cpus,
            t.cpus,
            gpus(t),
            t.alloc_memory_mb,
            t.memory_mb,
            count(summary.snapshot.running),
            count(summary.snapshot.pending)
        ));
        if let Some(name) = args["partition"].as_str().filter(|n| !n.is_empty()) {
            if !summary.partitions.iter().any(|p| p.name == name) {
                out.push(format!(
                    "There is no partition named {name} that your account sees."
                ));
            } else {
                out.push(format!(
                    "Nodes in {name} (name, state, CPUs in use/total, memory in use/total MB, GPUs in use/total):"
                ));
                for n in summary
                    .snapshot
                    .nodes
                    .iter()
                    .filter(|n| n.in_partition(name))
                {
                    out.push(format!(
                        "- {}: {}, CPUs {}/{}, memory {}/{} MB, GPUs {}/{}",
                        n.name,
                        n.state,
                        n.alloc_cpus,
                        n.cpus,
                        n.alloc_memory_mb,
                        n.memory_mb,
                        n.alloc_gpus,
                        n.gpus
                    ));
                }
            }
        }
        Ok(out.join("\n"))
    }

    /// The cluster's nodes and the queue's size, asked with this person's token at
    /// most once every SHARED_FOR for everyone who looks at the cluster.
    async fn snapshot(&mut self) -> Result<Arc<Snapshot>, String> {
        let slot = {
            let mut looks = SNAPSHOTS.lock().unwrap_or_else(PoisonError::into_inner);
            let base = self.base.to_string();
            if looks.len() >= SNAPSHOTS_KEPT && !looks.contains_key(&base) {
                // Room for this one: looks nobody is taking that have gone stale.
                looks.retain(|_, look| {
                    Arc::strong_count(look) > 1
                        || look.try_lock().is_ok_and(|taken| {
                            taken.as_ref().is_some_and(|s| s.at.elapsed() < SHARED_FOR)
                        })
                });
            }
            looks.entry(base).or_default().clone()
        };
        // One look at a time per cluster: whoever waits gets the look just taken.
        let mut slot = slot.lock().await;
        if let Some(snapshot) = slot.as_ref().filter(|s| s.at.elapsed() < SHARED_FOR) {
            return Ok(snapshot.clone());
        }
        let nodes = self.call_api(reqwest::Method::GET, "nodes", None).await?;
        let diag = self
            .call_api(reqwest::Method::GET, "diag", None)
            .await
            .unwrap_or(Value::Null);
        let snapshot = Arc::new(Snapshot {
            at: Instant::now(),
            nodes: nodes["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(Node::read)
                .collect(),
            running: num(&diag["statistics"]["jobs_running"]),
            pending: num(&diag["statistics"]["jobs_pending"]),
        });
        *slot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Each partition the person's account sees, with what its nodes can run now, and
    /// the same for all of those nodes together. Partitions are asked with the
    /// person's own token every time, so each person sees only what Slurm shows them,
    /// and the token is checked even when the nodes come from someone else's look.
    async fn summary(&mut self) -> Result<Summary, String> {
        let partitions = self
            .call_api(reqwest::Method::GET, "partitions", None)
            .await?;
        let snapshot = self.snapshot().await?;
        let partitions: Vec<Partition> = partitions["partitions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let name = text(&p["name"]);
                let mut capacity = Capacity::default();
                for n in snapshot.nodes.iter().filter(|n| n.in_partition(&name)) {
                    capacity.add(n);
                }
                Partition {
                    state: text(&p["partition"]["state"]),
                    max_time: minutes(&p["maximums"]["time"]),
                    name,
                    capacity,
                }
            })
            .collect();
        let mut total = Capacity::default();
        for n in snapshot
            .nodes
            .iter()
            .filter(|n| partitions.iter().any(|p| n.in_partition(&p.name)))
        {
            total.add(n);
        }
        Ok(Summary {
            partitions,
            total,
            snapshot,
        })
    }

    /// The person's running and pending jobs, newest first, from the accounting
    /// database, which filters by user (the scheduler's job list cannot).
    async fn own_jobs(&mut self, states: &[&str]) -> Result<Vec<Value>, String> {
        let mut jobs = vec![];
        for state in states {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("users", &self.user)
                .append_pair("state", state)
                .append_pair("skip_steps", "true")
                .finish();
            let data = self.call_db(&format!("jobs?{query}")).await?;
            jobs.extend(data["jobs"].as_array().cloned().unwrap_or_default());
        }
        jobs.sort_by_key(|j| std::cmp::Reverse(num(&j["job_id"]).unwrap_or(0)));
        Ok(jobs)
    }

    /// The person's latest `wanted` jobs that ended in the last `days` days, the most
    /// recent end first. Accounting has no limit on how many jobs it sends, and a busy
    /// person ends hundreds a day, so Chat asks for the last hour first and only then
    /// for older stretches (WINDOWS), each without its steps, until it has enough.
    async fn finished_jobs(&mut self, days: i64, wanted: usize) -> Result<Vec<Value>, String> {
        let now = chrono::Utc::now().timestamp();
        let since = now - days * 86_400;
        let mut jobs: Vec<Value> = vec![];
        let mut until = now;
        for hours in WINDOWS {
            let from = (now - hours * 3_600).max(since);
            if from >= until {
                break;
            }
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("users", &self.user)
                .append_pair("start_time", &from.to_string())
                .append_pair("end_time", &until.to_string())
                .append_pair("skip_steps", "true")
                .finish();
            let data = self.call_db(&format!("jobs?{query}")).await?;
            // A job that ran across two stretches comes back in both.
            for job in data["jobs"].as_array().into_iter().flatten() {
                if !jobs.iter().any(|j| j["job_id"] == job["job_id"]) {
                    jobs.push(job.clone());
                }
            }
            if ended_since(jobs.clone(), since).len() >= wanted {
                break;
            }
            until = from;
        }
        let mut ended = ended_since(jobs, since);
        ended.truncate(wanted);
        Ok(ended)
    }

    async fn jobs(&mut self, args: &Value) -> Result<String, String> {
        let state = args["state"]
            .as_str()
            .map(str::to_ascii_uppercase)
            .filter(|s| ACTIVE.contains(&s.as_str()));
        let states: Vec<&str> = match &state {
            Some(s) => vec![s.as_str()],
            None => ACTIVE.to_vec(),
        };
        let own: Vec<Value> = self.own_jobs(&states).await?.iter().map(own_job).collect();
        if !own.is_empty() {
            self.card =
                Some(json!({"kind":"slurm-jobs","jobs":own.iter().take(25).collect::<Vec<_>>()}));
        }
        let lines: Vec<String> = own
            .iter()
            .map(|job| {
                format!(
                    "- {} {} [{}] partition {}, ran {} of {}, nodes {}{}",
                    job["id"],
                    job["name"].as_str().unwrap_or(""),
                    job["state"].as_str().unwrap_or(""),
                    job["partition"].as_str().unwrap_or(""),
                    job["elapsed"].as_str().unwrap_or(""),
                    job["timeLimit"].as_str().unwrap_or(""),
                    job["nodes"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .unwrap_or("-"),
                    match job["reason"].as_str() {
                        Some(r) if !r.is_empty() => format!(", reason {r}"),
                        _ => String::new(),
                    }
                )
            })
            .collect();
        let mut text = if lines.is_empty() {
            format!(
                "No {} jobs of yours.",
                state
                    .as_deref()
                    .unwrap_or("running or pending")
                    .to_lowercase()
            )
        } else {
            lines.join("\n")
        };
        if let Some(days) = args["finished_days"].as_i64() {
            let days = days.clamp(1, FINISHED_DAYS_MAX);
            let finished = self.finished_jobs(days, FINISHED_LISTED).await?;
            text.push_str(&format!("\n\nEnded in the last {days} days:\n"));
            if finished.is_empty() {
                text.push_str("none");
            }
            let lines: Vec<String> = finished
                .iter()
                .map(|j| {
                    let job = own_job(j);
                    format!(
                        "- {} {} [{}] partition {}, ran {}, ended {}, exit code {}",
                        job["id"],
                        job["name"].as_str().unwrap_or(""),
                        job["state"].as_str().unwrap_or(""),
                        job["partition"].as_str().unwrap_or(""),
                        job["elapsed"].as_str().unwrap_or(""),
                        time(&j["time"]["end"]),
                        job["exit"].as_i64().map_or("-".into(), |c| c.to_string())
                    )
                })
                .collect();
            text.push_str(&lines.join("\n"));
        }
        Ok(text)
    }

    async fn job(&mut self, args: &Value) -> Result<String, String> {
        let id = job_id(args)?;
        // The scheduler forgets a job minutes after it ends; accounting keeps it.
        let data = match self
            .call_api(reqwest::Method::GET, &format!("job/{id}"), None)
            .await
        {
            Ok(data) => data,
            Err(error) => {
                return match self.accounted(id).await {
                    Some(j) => {
                        self.card = Some(json!({"kind":"slurm-job","job":own_job(&j)}));
                        Ok(finished_job(id, &j))
                    }
                    None => Err(error),
                }
            }
        };
        let Some(j) = data["jobs"].as_array().and_then(|a| a.first()) else {
            return Err(format!("Slurm has no job {id}"));
        };
        let exit = num(&j["exit_code"]["return_code"])
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".into());
        self.card = Some(json!({"kind":"slurm-job","job":live_job(id, j)}));
        Ok([
            format!("Job {id}: {} [{}]", text(&j["name"]), text(&j["job_state"])),
            format!(
                "User {}, account {}, partition {}",
                text(&j["user_name"]),
                text(&j["account"]),
                text(&j["partition"])
            ),
            format!("Reason: {}", text(&j["state_reason"])),
            format!(
                "Nodes {}, CPUs {}, time limit {}",
                text(&j["nodes"]),
                num(&j["cpus"]).unwrap_or(0),
                minutes(&j["time_limit"])
            ),
            format!(
                "Submitted {}, started {}, ended {}",
                time(&j["submit_time"]),
                time(&j["start_time"]),
                time(&j["end_time"])
            ),
            format!("Exit code {exit}"),
            format!(
                "Working directory {}",
                text(&j["current_working_directory"])
            ),
            format!(
                "Output {}, errors {}",
                text(&j["standard_output"]),
                text(&j["standard_error"])
            ),
            format!("Command {}", text(&j["command"])),
        ]
        .join("\n"))
    }

    /// One job from accounting, which keeps jobs after the scheduler forgets them.
    async fn accounted(&mut self, id: i64) -> Option<Value> {
        let data = self.call_db(&format!("job/{id}")).await.ok()?;
        data["jobs"].as_array()?.first().cloned()
    }

    /// Where a job stands, from the scheduler or, once it forgets the job, accounting.
    pub async fn standing(&mut self, id: i64) -> Option<Standing> {
        if let Ok(data) = self
            .call_api(reqwest::Method::GET, &format!("job/{id}"), None)
            .await
        {
            if let Some(j) = data["jobs"].as_array().and_then(|a| a.first()) {
                return Some(Standing {
                    name: text(&j["name"]),
                    state: text(&j["job_state"]),
                    reason: text(&j["state_reason"]),
                    node: text(&j["nodes"]),
                    exit: num(&j["exit_code"]["return_code"]),
                    signal: num(&j["exit_code"]["signal"]["id"]),
                    submitted: num(&j["submit_time"]),
                });
            }
        }
        self.accounted(id).await.map(|j| Standing {
            name: text(&j["name"]),
            state: text(&j["state"]["current"]),
            reason: text(&j["state"]["reason"]),
            node: text(&j["nodes"]),
            exit: num(&j["exit_code"]["return_code"]),
            signal: num(&j["exit_code"]["signal"]["id"]),
            submitted: num(&j["time"]["submission"]),
        })
    }

    /// The job's state, such as RUNNING or COMPLETED, from the scheduler or accounting.
    pub async fn state_of(&mut self, id: i64) -> Option<String> {
        if let Ok(data) = self
            .call_api(reqwest::Method::GET, &format!("job/{id}"), None)
            .await
        {
            if let Some(j) = data["jobs"].as_array().and_then(|a| a.first()) {
                return Some(text(&j["job_state"]));
            }
        }
        self.accounted(id)
            .await
            .map(|j| text(&j["state"]["current"]))
    }

    /// Submits the job. With `upload`, the job also sends the end of its output there
    /// as it ends. Returns what to tell the model and the job id.
    pub async fn submit(
        &mut self,
        args: &Value,
        upload: Option<&Url>,
    ) -> Result<(String, i64), String> {
        let script = args["script"].as_str().unwrap_or("").trim_start();
        if script.is_empty() || script.len() > 256 * 1024 {
            return Err("The script must be between 1 byte and 256 KB".into());
        }
        let script = if script.starts_with("#!") {
            script.to_owned()
        } else {
            format!("#!/bin/bash\n{script}")
        };
        let directory = args["working_directory"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("/home/{}", self.user));
        let mut job = json!({
            "name": args["name"].as_str().unwrap_or("chat-job"),
            "current_working_directory": directory,
            "environment": ["PATH=/usr/local/bin:/usr/bin:/bin"],
        });
        if let Some(p) = args["partition"].as_str() {
            job["partition"] = json!(p);
        }
        if let Some(m) = args["time_limit_minutes"].as_i64() {
            job["time_limit"] = json!({"set":true,"number":m});
        }
        if let Some(c) = args["cpus"].as_i64() {
            job["cpus_per_task"] = json!(c);
        }
        if let Some(t) = args["tasks"].as_i64() {
            job["tasks"] = json!(t);
        }
        if let Some(n) = args["nodes"].as_i64() {
            job["minimum_nodes"] = json!(n);
        }
        if let Some(m) = args["memory_mb"].as_i64() {
            job["memory_per_node"] = json!({"set":true,"number":m});
        }
        if let Some(o) = args["output"].as_str() {
            job["standard_output"] = json!(o);
        }
        // Where Slurm writes the output, as the job's shell names it, when Chat can
        // follow the pattern: then the job sends the end of that file back.
        let output = args["output"].as_str().unwrap_or(DEFAULT_OUTPUT);
        let script = match (upload, output_path(output)) {
            (Some(upload), Some(path)) => {
                job["standard_output"] = json!(output);
                returning_output(&script, upload, &path)
            }
            _ => script,
        };
        let (id, warnings) = self.submit_job(script, job.clone()).await?;
        self.card = Some(json!({"kind":"slurm-job","job":{
            "id": id,
            "name": job["name"],
            "state": "PENDING",
            "partition": job["partition"].as_str().unwrap_or(""),
            "timeLimit": minutes(&job["time_limit"]),
            "limitMinutes": num(&job["time_limit"]),
            "submitted": chrono::Utc::now().timestamp(),
        }}));
        let text = format!(
            "Submitted job {id} as {} in {}.{}",
            self.user,
            job["current_working_directory"].as_str().unwrap_or(""),
            if warnings.is_empty() {
                String::new()
            } else {
                format!(" Warnings: {}", warnings.join("; "))
            }
        );
        Ok((text, id))
    }

    /// Submits a batch script with the job's settings, as the person: the job id and
    /// Slurm's warnings.
    pub async fn submit_job(
        &mut self,
        script: String,
        job: Value,
    ) -> Result<(i64, Vec<String>), String> {
        let result = self
            .call_api(
                reqwest::Method::POST,
                "job/submit",
                Some(json!({"script":script,"job":job})),
            )
            .await?;
        let id = num(&result["job_id"]).ok_or("Slurm did not return a job id")?;
        let warnings: Vec<String> = result["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|w| text(&w["description"]))
            .filter(|w| !w.is_empty())
            .collect();
        Ok((id, warnings))
    }

    pub async fn cancel(&mut self, id: i64) -> Result<(), String> {
        self.call_api(reqwest::Method::DELETE, &format!("job/{id}"), None)
            .await?;
        // The person ended a job: the next look lists recent ends again to show it.
        RECENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.recent_key());
        Ok(())
    }

    fn recent_key(&self) -> RecentKey {
        (self.base.to_string(), self.user.clone())
    }

    /// The person's latest ended jobs for the Clusters page, listed at most once every
    /// RECENT_FOR. Recent ends are a convenience: none when accounting can't list them.
    async fn recent(&mut self) -> Vec<Value> {
        let key = self.recent_key();
        let kept = RECENT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .filter(|(at, _)| at.elapsed() < RECENT_FOR)
            .map(|(_, jobs)| jobs.clone());
        if let Some(jobs) = kept {
            return jobs;
        }
        let Ok(ended) = self.finished_jobs(RECENT_DAYS, RECENT_LISTED).await else {
            return vec![];
        };
        let jobs: Vec<Value> = ended.iter().map(own_job).collect();
        let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
        if recent.len() >= RECENT_KEPT {
            recent.retain(|_, (at, _)| at.elapsed() < RECENT_FOR);
        }
        if recent.len() >= RECENT_KEPT {
            let oldest = recent
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                recent.remove(&oldest);
            }
        }
        recent.insert(key, (Instant::now(), jobs.clone()));
        jobs
    }

    /// The Slurm user the client acts as.
    pub fn user(&self) -> &str {
        &self.user
    }
}

impl Client {
    /// What each partition can run now, the queue and the person's own jobs, for the
    /// Clusters page.
    pub async fn status(&mut self) -> Result<Value, String> {
        let summary = self.summary().await?;
        let mine = self.own_jobs(&ACTIVE).await?;
        let mine: Vec<Value> = mine.iter().take(25).map(own_job).collect();
        let recent = self.recent().await;
        let partitions: Vec<Value> = summary
            .partitions
            .iter()
            .map(|p| {
                let mut v = p.capacity.json();
                v["name"] = json!(p.name);
                v["state"] = json!(p.state);
                v["maxTime"] = json!(p.max_time);
                v
            })
            .collect();
        Ok(json!({
            "user": self.user,
            "recent": recent,
            "partitions": partitions,
            "totals": summary.total.json(),
            "queue": {
                "running": summary.snapshot.running,
                "pending": summary.snapshot.pending,
            },
            "jobs": mine,
        }))
    }
}

/// Slurm's own default output file, in the working directory.
const DEFAULT_OUTPUT: &str = "slurm-%j.out";

/// Whether Chat can follow the job's output file pattern, so the job can send its
/// output back.
pub(super) fn output_followed(args: &Value) -> bool {
    output_path(args["output"].as_str().unwrap_or(DEFAULT_OUTPUT)).is_some()
}
/// The most of a job's output that comes back: its last 1 MiB.
pub const RETURNED_OUTPUT: usize = 1024 * 1024;

/// An output file pattern (`--output`) as a path the job's shell expands, or None for
/// patterns Chat can't follow (such as `%4j`) or characters the shell would read.
fn output_path(pattern: &str) -> Option<String> {
    if pattern.is_empty()
        || pattern
            .chars()
            .any(|c| matches!(c, '"' | '$' | '`' | '\\') || c.is_control())
    {
        return None;
    }
    let mut path = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            path.push(c);
            continue;
        }
        path.push_str(match chars.next()? {
            'j' => "${SLURM_JOB_ID}",
            'x' => "${SLURM_JOB_NAME}",
            'u' => "${USER}",
            'A' => "${SLURM_ARRAY_JOB_ID:-$SLURM_JOB_ID}",
            'a' => "${SLURM_ARRAY_TASK_ID}",
            'N' => "$(hostname -s)",
            '%' => "%",
            _ => return None,
        });
    }
    Some(path)
}

/// The job script Chat submits to bring output back: it runs the person's script
/// unchanged, then uploads the end of the output file to `upload`, a link that can
/// write that one object. It also sends it when the job is cancelled or runs out of
/// time, since Slurm sends SIGTERM before it kills the job.
fn returning_output(script: &str, upload: &Url, path: &str) -> String {
    let end = format!("OBLETH_CHAT_SCRIPT_{}", uuid::Uuid::new_v4().simple());
    // A presigned URL is percent-encoded, so it holds no quote to escape.
    let url = upload.as_str().replace('\'', "%27");
    format!(
        r#"#!/bin/bash
# Chat runs the script below unchanged, then sends the end of this job's output back
# to Chat, so the chat that submitted it can read it.
chat_script=$(mktemp "${{TMPDIR:-/tmp}}/chat-job.XXXXXX") || exit 1
cat > "$chat_script" <<'{end}'
{script}
{end}
chmod +x "$chat_script"
chat_sent=
chat_send() {{
  [ -n "$chat_sent" ] && return
  chat_sent=1
  chat_tail=$(mktemp "${{TMPDIR:-/tmp}}/chat-out.XXXXXX") || return
  tail -c {RETURNED_OUTPUT} "{path}" > "$chat_tail" 2>/dev/null
  curl -s --connect-timeout 10 -m 60 -T "$chat_tail" '{url}' > /dev/null 2>&1
  rm -f "$chat_tail" "$chat_script"
}}
trap 'chat_send; exit 143' TERM INT
"$chat_script"
chat_status=$?
chat_send
exit $chat_status
"#
    )
}

/// One job as accounting describes it, for Job details once the scheduler forgot it.
fn finished_job(id: i64, j: &Value) -> String {
    let exit = num(&j["exit_code"]["return_code"])
        .map(|c| c.to_string())
        .unwrap_or_else(|| "-".into());
    let file = |expanded: &str, plain: &str| {
        Some(text(&j[expanded]))
            .filter(|f| !f.is_empty())
            .unwrap_or_else(|| text(&j[plain]))
    };
    [
        format!(
            "Job {id}: {} [{}], from accounting (the scheduler no longer lists it)",
            text(&j["name"]),
            text(&j["state"]["current"])
        ),
        format!(
            "User {}, account {}, partition {}",
            text(&j["user"]),
            text(&j["account"]),
            text(&j["partition"])
        ),
        format!("Reason: {}", text(&j["state"]["reason"])),
        format!(
            "Nodes {}, ran {} of {}",
            text(&j["nodes"]),
            duration(num(&j["time"]["elapsed"]).unwrap_or(0)),
            minutes(&j["time"]["limit"])
        ),
        format!(
            "Submitted {}, started {}, ended {}",
            time(&j["time"]["submission"]),
            time(&j["time"]["start"]),
            time(&j["time"]["end"])
        ),
        format!("Exit code {exit}"),
        format!("Working directory {}", text(&j["working_directory"])),
        format!(
            "Output {}, errors {}",
            file("stdout_expanded", "stdout"),
            file("stderr_expanded", "stderr")
        ),
    ]
    .join("\n")
}

/// Accounting's jobs that ended at or after `since`, the most recent end first: it also
/// returns jobs still running or pending, and ones that started before but ended after.
fn ended_since(jobs: Vec<Value>, since: i64) -> Vec<Value> {
    let mut jobs: Vec<Value> = jobs
        .into_iter()
        .filter(|j| num(&j["time"]["end"]).is_some_and(|end| end >= since))
        .filter(|j| {
            !ACTIVE
                .iter()
                .any(|a| text(&j["state"]["current"]).contains(a))
        })
        .collect();
    jobs.sort_by_key(|j| std::cmp::Reverse(num(&j["time"]["end"]).unwrap_or(0)));
    jobs.truncate(FINISHED_LISTED);
    jobs
}

/// The states the person's job list shows, asked for one at a time.
const ACTIVE: [&str; 2] = ["RUNNING", "PENDING"];
/// How far back the Jobs tool may list finished jobs, and how many it lists.
const FINISHED_DAYS_MAX: i64 = 30;
const FINISHED_LISTED: usize = 20;
/// The Clusters page lists this many jobs that ended at most this many days back.
const RECENT_DAYS: i64 = 7;
const RECENT_LISTED: usize = 10;
/// How far back, in hours, each request for ended jobs reaches: the next only when the
/// ones before found too few.
const WINDOWS: [i64; 5] = [1, 6, 24, 7 * 24, FINISHED_DAYS_MAX * 24];

/// One of the person's jobs from the accounting database.
/// One job as the scheduler describes it (GET job/{id}), in the shape of `own_job`.
fn live_job(id: i64, j: &Value) -> Value {
    let positive = |v: &Value| num(v).filter(|t| *t > 0);
    json!({
        "id": id,
        "name": text(&j["name"]),
        "state": text(&j["job_state"]),
        "partition": text(&j["partition"]),
        "timeLimit": minutes(&j["time_limit"]),
        "limitMinutes": num(&j["time_limit"]),
        "nodes": text(&j["nodes"]).replace("None assigned", ""),
        "reason": j["state_reason"].as_str().filter(|r| *r != "None").unwrap_or(""),
        "cpus": num(&j["cpus"]),
        "submitted": positive(&j["submit_time"]),
        "started": positive(&j["start_time"]),
        "ended": positive(&j["end_time"]),
        "exit": num(&j["exit_code"]["return_code"]),
    })
}

fn own_job(j: &Value) -> Value {
    let state = text(&j["state"]["current"]);
    json!({
        "id": num(&j["job_id"]),
        "name": text(&j["name"]),
        "state": state,
        "partition": text(&j["partition"]),
        "elapsed": if state.contains("PENDING") { "-".into() } else { duration(num(&j["time"]["elapsed"]).unwrap_or(0)) },
        "timeLimit": minutes(&j["time"]["limit"]),
        "limitMinutes": num(&j["time"]["limit"]),
        "nodes": text(&j["nodes"]).replace("None assigned", ""),
        "reason": j["state"]["reason"].as_str().filter(|r| *r != "None").unwrap_or(""),
        "submitted": num(&j["time"]["submission"]),
        "started": num(&j["time"]["start"]).filter(|t| *t > 0),
        "ended": num(&j["time"]["end"]).filter(|t| *t > 0),
        "exit": num(&j["exit_code"]["return_code"]),
    })
}

fn not_offered() -> String {
    format!(
        "This server does not offer the Slurm REST API {} to {}. If it runs a newer one, set that version on the cluster.",
        VERSIONS[VERSIONS.len() - 1],
        VERSIONS[0]
    )
}

/// What a change does, for the person asked to allow it: the job submitted, with what
/// it asks for, or the job cancelled. Each value is read as `submit` reads it, so one
/// the request would ignore is not shown.
pub fn changes(tool: &str, args: &Value) -> Result<Vec<Value>, String> {
    match tool {
        "submit" => {
            let script = args["script"].as_str().unwrap_or("").trim_start();
            if script.is_empty() || script.len() > 256 * 1024 {
                return Err("The script must be between 1 byte and 256 KB".into());
            }
            let minutes = args["time_limit_minutes"]
                .as_i64()
                .map(|m| match (m / 60, m % 60) {
                    (0, m) => format!("{m} min"),
                    (h, 0) => format!("{h} h"),
                    (h, m) => format!("{h} h {m} min"),
                });
            let memory = args["memory_mb"].as_i64().map(|mb| match mb {
                mb if mb >= 1024 && mb % 1024 == 0 => format!("{} GB per node", mb / 1024),
                mb => format!("{mb} MB per node"),
            });
            let count = |key: &str| args[key].as_i64().map(|n| n.to_string());
            let text = |key: &str| args[key].as_str().map(str::to_owned);
            let facts: Vec<Value> = [
                (
                    "Partition",
                    Some(text("partition").unwrap_or_else(|| "default".into())),
                ),
                ("Time limit", minutes),
                ("CPUs per task", count("cpus")),
                ("Tasks", count("tasks")),
                ("Nodes", count("nodes")),
                ("Memory", memory),
                ("Working directory", text("working_directory")),
                ("Output", text("output")),
            ]
            .into_iter()
            .filter_map(|(name, value)| value.map(|value| json!([name, value])))
            .collect();
            Ok(vec![
                json!({"verb":"Submit","what":args["name"].as_str().unwrap_or("chat-job"),"facts":facts}),
            ])
        }
        "cancel" => Ok(vec![
            json!({"verb":"Cancel","what":format!("job {}", job_id(args)?),"facts":[]}),
        ]),
        name if name.starts_with("files_") => super::files::changes(name, args),
        _ => Ok(vec![]),
    }
}

pub(super) fn job_id(args: &Value) -> Result<i64, String> {
    args["job_id"]
        .as_i64()
        .or_else(|| args["job_id"].as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|id| *id > 0)
        .ok_or_else(|| "job_id must be a positive number".into())
}

fn time(value: &Value) -> String {
    num(value)
        .filter(|t| *t > 0)
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map_or("-".into(), |t| t.format("%Y-%m-%d %H:%M UTC").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// slurmrestd v0.0.45 for alice, whose ended jobs are `ends` (seconds before now),
    /// with accounting's time window; it records each query for jobs. `ping` is the
    /// status every version's ping answers with.
    async fn accounting(ends: Vec<i64>, ping: u16) -> (Client, Arc<Mutex<Vec<String>>>) {
        use axum::{extract::RawQuery, routing::get, Json, Router};
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = asked.clone();
        let now = chrono::Utc::now().timestamp();
        let app = Router::new()
            .route(
                "/slurm/{version}/ping",
                get(move |axum::extract::Path(v): axum::extract::Path<String>| async move {
                    let status = if v == "v0.0.45" { ping } else { 404 };
                    (axum::http::StatusCode::from_u16(status).unwrap(), Json(json!({})))
                }),
            )
            .route(
                "/slurmdb/v0.0.45/jobs",
                get(move |RawQuery(query): RawQuery| async move {
                    let query = query.unwrap_or_default();
                    seen.lock().unwrap().push(query.clone());
                    let param = |name: &str| {
                        url::form_urlencoded::parse(query.as_bytes())
                            .find(|(k, _)| k == name)
                            .and_then(|(_, v)| v.parse::<i64>().ok())
                    };
                    if query.contains("state=") {
                        return Json(json!({"jobs": []}));
                    }
                    let (from, until) = (param("start_time").unwrap_or(0), param("end_time").unwrap_or(i64::MAX));
                    let jobs: Vec<Value> = ends
                        .iter()
                        .map(|ago| now - ago)
                        .filter(|end| (from..=until).contains(end))
                        .map(|end| json!({"job_id": end, "state": {"current": ["COMPLETED"]}, "time": {"end": end, "elapsed": 60}}))
                        .collect();
                    Json(json!({"jobs": jobs}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new(
            reqwest::Client::new(),
            base.parse().unwrap(),
            "alice".into(),
            "t".into(),
            None,
        );
        (client, asked)
    }

    #[tokio::test]
    async fn ended_jobs_are_asked_for_an_hour_first_and_further_back_only_when_too_few() {
        // A busy person, a job ending every three minutes for two days: the last hour
        // holds the twenty listed, so that is all accounting is asked for.
        let busy: Vec<i64> = (1..960).map(|n| n * 180).collect();
        let (mut client, asked) = accounting(busy, 200).await;
        let (_, text) = client
            .call("jobs", &json!({"finished_days": 30}))
            .await
            .unwrap();
        assert_eq!(text.matches("\n- ").count(), 20, "{text}");
        let asked = asked.lock().unwrap().clone();
        let ended: Vec<&String> = asked.iter().filter(|q| q.contains("start_time")).collect();
        assert_eq!(ended.len(), 1, "{asked:?}");
        assert!(
            asked.iter().all(|q| q.contains("skip_steps=true")),
            "{asked:?}"
        );
        let window = |q: &str| {
            let at = |name: &str| {
                url::form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k == name)
                    .unwrap()
                    .1
                    .parse::<i64>()
                    .unwrap()
            };
            at("end_time") - at("start_time")
        };
        assert_eq!(window(ended[0]), 3_600);

        // A quiet person: each request reaches further back, where the last one stopped.
        let (mut client, asked) =
            accounting(vec![2 * 86_400, 10 * 86_400, 20 * 86_400, 40 * 86_400], 200).await;
        let (_, text) = client
            .call("jobs", &json!({"finished_days": 30}))
            .await
            .unwrap();
        assert_eq!(text.matches("\n- ").count(), 3, "{text}");
        let asked = asked.lock().unwrap().clone();
        let ended: Vec<&String> = asked.iter().filter(|q| q.contains("start_time")).collect();
        assert_eq!(ended.len(), 5, "{asked:?}");
        assert_eq!(
            ended.iter().map(|q| window(q)).collect::<Vec<_>>(),
            [3_600, 5 * 3_600, 18 * 3_600, 6 * 86_400, 23 * 86_400]
        );
    }

    #[tokio::test]
    async fn a_failing_server_is_named_as_failing_and_only_missing_versions_as_missing() {
        let (mut client, _) = accounting(vec![], 502).await;
        let error = client.call("jobs", &json!({})).await.unwrap_err();
        assert_eq!(
            error,
            "slurmrestd answered HTTP 502 when Chat asked for its API version"
        );
        let (mut client, _) = accounting(vec![], 404).await;
        assert_eq!(
            client.call("jobs", &json!({})).await.unwrap_err(),
            not_offered()
        );
        // Nothing listens there.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let mut client = Client::new(
            reqwest::Client::new(),
            closed.parse().unwrap(),
            "alice".into(),
            "t".into(),
            None,
        );
        assert_eq!(
            client.call("jobs", &json!({})).await.unwrap_err(),
            "Could not reach slurmrestd"
        );
    }

    #[test]
    fn an_error_from_slurm_keeps_the_reason_beside_what_failed() {
        // As slurmrestd 26.05 answers a job that asks for more memory than any node has
        let refused = json!({"description": "Batch job submission failed", "error_number": 2014, "error": "Requested node configuration is not available", "source": "slurm_submit_batch_job()"});
        assert_eq!(
            error_text(&refused),
            "Batch job submission failed: Requested node configuration is not available"
        );
        assert_eq!(
            error_text(&json!({"description": "the job list is too large"})),
            "the job list is too large"
        );
        assert_eq!(
            error_text(&json!({"description": "", "error": "Invalid job id specified"})),
            "Invalid job id specified"
        );
        assert_eq!(
            error_text(
                &json!({"description": "Could not parse the query", "error": "Unspecified error"})
            ),
            "Could not parse the query"
        );
        assert_eq!(
            error_text(
                &json!({"description": "Invalid partition name specified", "error": "Invalid partition name specified"})
            ),
            "Invalid partition name specified"
        );
        assert_eq!(error_text(&json!({})), "");
    }

    #[test]
    fn finished_jobs_are_those_that_ended_in_the_window_latest_first() {
        let job = |id: i64, state: &str, end: i64| json!({"job_id": id, "state": {"current": [state]}, "time": {"end": end}});
        let jobs = vec![
            job(1, "COMPLETED", 1_000),
            job(2, "FAILED", 3_000),
            job(3, "RUNNING", 0),
            job(4, "TIMEOUT", 2_000),
            job(5, "PENDING", 0),
        ];
        let ids: Vec<i64> = ended_since(jobs, 1_500)
            .iter()
            .filter_map(|j| num(&j["job_id"]))
            .collect();
        assert_eq!(ids, vec![2, 4]);
    }

    #[test]
    fn a_job_reads_the_same_for_a_card_from_the_scheduler_and_from_accounting() {
        let live = json!({"name":"sweep-64","job_state":["RUNNING"],"partition":"gpu","nodes":"g042","cpus":{"set":true,"number":8},
            "time_limit":{"set":true,"number":120},"state_reason":"None","submit_time":{"set":true,"number":1795000000},
            "start_time":{"set":true,"number":1795000300},"end_time":{"set":true,"number":0},"exit_code":{"return_code":{"set":false}}});
        assert_eq!(
            live_job(4821968, &live),
            json!({"id":4821968,"name":"sweep-64","state":"RUNNING","partition":"gpu","timeLimit":"2h00m","limitMinutes":120,
                "nodes":"g042","reason":"","cpus":8,"submitted":1795000000,"started":1795000300,"ended":null,"exit":null})
        );
        let waiting = json!({"name":"sweep-256","job_state":"PENDING","partition":"gpu","nodes":"None assigned","state_reason":"Priority",
            "time_limit":{"infinite":true},"submit_time":1795000000,"start_time":0});
        let card = live_job(7, &waiting);
        assert_eq!(
            (
                &card["state"],
                &card["nodes"],
                &card["reason"],
                &card["timeLimit"],
                &card["limitMinutes"],
                &card["started"]
            ),
            (
                &json!("PENDING"),
                &json!(""),
                &json!("Priority"),
                &json!("unlimited"),
                &Value::Null,
                &Value::Null
            )
        );
        let accounted = json!({"job_id":4821001,"name":"sweep-32","state":{"current":["COMPLETED"],"reason":"None"},"partition":"gpu","nodes":"g017",
            "time":{"elapsed":754,"limit":{"set":true,"number":60},"submission":1794990000,"start":1794990100,"end":1794990854},
            "exit_code":{"return_code":{"set":true,"number":0}}});
        let card = own_job(&accounted);
        assert_eq!(
            (
                &card["id"],
                &card["state"],
                &card["elapsed"],
                &card["limitMinutes"],
                &card["started"],
                &card["ended"],
                &card["exit"]
            ),
            (
                &json!(4821001),
                &json!("COMPLETED"),
                &json!("12m34s"),
                &json!(60),
                &json!(1794990100),
                &json!(1794990854),
                &json!(0)
            )
        );
    }

    #[test]
    fn slurm_numbers_and_times_read_every_shape() {
        assert_eq!(num(&json!(5)), Some(5));
        assert_eq!(
            num(&json!({"set":true,"infinite":false,"number":30})),
            Some(30)
        );
        assert_eq!(num(&json!({"set":false,"number":0})), None);
        assert_eq!(minutes(&json!({"set":true,"number":90})), "1h30m");
        assert_eq!(
            minutes(&json!({"set":true,"infinite":true,"number":0})),
            "unlimited"
        );
        assert_eq!(
            text(&json!(["RUNNING", "COMPLETING"])),
            "RUNNING,COMPLETING"
        );
        assert_eq!(job_id(&json!({"job_id":"42"})), Ok(42));
        assert!(job_id(&json!({"job_id":-1})).is_err());
        assert_eq!(
            tools(false, false).iter().filter(|t| !t.read_only).count(),
            2
        );
        // Job output only reads.
        assert_eq!(tools(true, false).len(), tools(false, false).len() + 1);
        assert_eq!(
            tools(true, false).iter().filter(|t| !t.read_only).count(),
            2
        );
    }

    #[test]
    fn nodes_count_gpus_and_what_can_start_jobs_the_way_sinfo_does() {
        assert_eq!(gpus("gpu:a100:4(S:0-1)"), 4);
        assert_eq!(gpus("gpu:h100:2(IDX:0-1),gpu:a30:1(IDX:N/A),shard:8"), 3);
        assert_eq!(gpus("gpu:a100:0(IDX:N/A)"), 0);
        assert_eq!(gpus("gpu(S:0,1)"), 1);
        assert_eq!(gpus(""), 0);
        let node = |state: Value, alloc: i64| {
            Node::read(
                &json!({"name":"n","state":state,"cpus":8,"alloc_cpus":alloc,"real_memory":1000,"alloc_memory":0,"gres":"gpu:a100:2(S:0)","gres_used":"gpu:a100:1(IDX:0)","partitions":["p"]}),
            )
        };
        let mut c = Capacity::default();
        c.add(&node(json!(["IDLE"]), 0));
        c.add(&node(json!(["MIXED", "PLANNED"]), 6));
        c.add(&node(json!(["IDLE", "DRAIN"]), 0));
        c.add(&node(json!(["DOWN", "NOT_RESPONDING"]), 0));
        c.add(&node(json!("IDLE+MAINTENANCE"), 0));
        assert_eq!((c.nodes, c.idle_nodes, c.unusable_nodes), (5, 1, 3));
        assert_eq!((c.cpus, c.alloc_cpus, c.idle_cpus), (40, 6, 10));
        assert_eq!((c.gpus, c.alloc_gpus, c.idle_gpus), (10, 5, 2));
        assert!(node(json!(["IDLE"]), 0).in_partition("p"));
        assert!(!node(json!(["IDLE"]), 0).in_partition("q"));
    }

    /// Runs the job script Chat submits the way Slurm would: its output going to the
    /// output file, with a `curl` that keeps what it was asked to upload.
    fn run_returning(
        script: &str,
        signal_after: Option<std::time::Duration>,
    ) -> (Option<i32>, String) {
        let dir =
            std::env::temp_dir().join(format!("job-output-{}", uuid::Uuid::new_v4().simple()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join("curl"),
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = -T ] && cp \"$2\" \"$UPLOADED\"; shift; done\n",
        )
        .unwrap();
        std::process::Command::new("chmod")
            .arg("+x")
            .arg(bin.join("curl"))
            .status()
            .unwrap();
        let upload =
            Url::parse("https://store.example/bucket/job-output/x?X-Amz-Signature=abc").unwrap();
        let wrapped = returning_output(script, &upload, &output_path("out-%j.txt").unwrap());
        std::fs::write(dir.join("job.sh"), wrapped).unwrap();
        let out = std::fs::File::create(dir.join("out-8.txt")).unwrap();
        let mut child = std::process::Command::new("setsid")
            .arg("bash")
            .arg("job.sh")
            .current_dir(&dir)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("SLURM_JOB_ID", "8")
            .env("TMPDIR", &dir)
            .env("UPLOADED", dir.join("uploaded"))
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        if let Some(after) = signal_after {
            std::thread::sleep(after);
            // Like scancel or a time limit: SIGTERM to every process of the job.
            std::process::Command::new("kill")
                .args(["-TERM", "--", &format!("-{}", child.id())])
                .status()
                .unwrap();
        }
        let status = child.wait().unwrap();
        let uploaded = std::fs::read_to_string(dir.join("uploaded")).unwrap_or_default();
        std::fs::remove_dir_all(&dir).ok();
        (status.code(), uploaded)
    }

    #[test]
    fn a_job_sends_the_end_of_its_output_and_keeps_its_exit_code() {
        if std::process::Command::new("setsid")
            .arg("true")
            .status()
            .is_err()
        {
            return;
        }
        let (code, uploaded) = run_returning(
            "#!/bin/bash\necho \"hello from $SLURM_JOB_ID\"\nexit 3",
            None,
        );
        assert_eq!(code, Some(3));
        assert_eq!(uploaded, "hello from 8\n");
        // Another interpreter's script runs as itself.
        let (code, uploaded) = run_returning("#!/bin/sh\nprintf 'sh too\\n'", None);
        assert_eq!((code, uploaded.as_str()), (Some(0), "sh too\n"));
    }

    #[test]
    fn a_cancelled_job_still_sends_its_output() {
        if std::process::Command::new("setsid")
            .arg("true")
            .status()
            .is_err()
        {
            return;
        }
        let (code, uploaded) = run_returning(
            "#!/bin/bash\necho started\nsleep 30\necho never",
            Some(std::time::Duration::from_millis(700)),
        );
        assert_eq!(code, Some(143));
        // What it printed before it was stopped, and the shell's note that it was.
        assert!(uploaded.starts_with("started\n"), "{uploaded}");
        assert!(!uploaded.contains("never"), "{uploaded}");
    }

    #[test]
    fn output_patterns_become_paths_the_job_expands() {
        assert_eq!(
            output_path("slurm-%j.out").as_deref(),
            Some("slurm-${SLURM_JOB_ID}.out")
        );
        assert_eq!(output_path("logs/%x-%A_%a.txt").as_deref(), Some("logs/${SLURM_JOB_NAME}-${SLURM_ARRAY_JOB_ID:-$SLURM_JOB_ID}_${SLURM_ARRAY_TASK_ID}.txt"));
        assert_eq!(output_path("100%%.log").as_deref(), Some("100%.log"));
        for refused in ["%4j.out", "a$(id).out", "a\"b", "x%"] {
            assert_eq!(output_path(refused), None, "{refused}");
        }
    }

    #[test]
    fn api_versions_look_like_slurmrestds() {
        assert!(valid_version("v0.0.45") && valid_version("v0.0.100"));
        for bad in [
            "0.0.45",
            "v0.0.4",
            "v0.0.4x",
            "v0.1.45",
            "v0.0.45/",
            "v0.0.1000",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }
}
