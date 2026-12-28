//! Minimal Kubernetes REST client for one namespace: create, read, list and delete
//! objects, and exec over the v5 WebSocket channel protocol. The service account
//! token is re-read on every call because projected tokens rotate.
use crate::config::env::text;
use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Method, StatusCode};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde_json::Value;
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Message},
    Connector,
};
use url::Url;

const SERVICE_ACCOUNT: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
/// Bytes kept per output stream; the newest bytes win.
pub const OUTPUT_LIMIT: usize = 256 * 1024;
/// How long opening an exec session may take.
const EXEC_CONNECT: Duration = Duration::from_secs(20);

pub type ExecSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone)]
pub struct Kube {
    http: reqwest::Client,
    tls: Arc<rustls::ClientConfig>,
    base: Url,
    token_file: PathBuf,
    namespace: String,
}

#[derive(Debug, Default)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// None when the process ended without an exit status (for example a timeout).
    pub exit_code: Option<i32>,
    pub truncated: bool,
}

impl Kube {
    /// In-cluster configuration, overridable for local development with
    /// OBLETH_CHAT_KUBE_API, OBLETH_CHAT_KUBE_TOKEN_FILE and OBLETH_CHAT_KUBE_CA_FILE.
    pub fn from_env(namespace: String) -> Result<Self> {
        let base = match text("OBLETH_CHAT_KUBE_API") {
            Some(url) => url,
            None => format!(
                "https://{}:{}",
                text("KUBERNETES_SERVICE_HOST")
                    .context("Kubernetes API address is not configured")?,
                text("KUBERNETES_SERVICE_PORT").unwrap_or_else(|| "443".into())
            ),
        };
        let base = Url::parse(&base).context("Invalid Kubernetes API URL")?;
        if base.scheme() != "https" {
            bail!("The Kubernetes API URL must use https");
        }
        let token_file = text("OBLETH_CHAT_KUBE_TOKEN_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("{SERVICE_ACCOUNT}/token")));
        let ca_file = text("OBLETH_CHAT_KUBE_CA_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("{SERVICE_ACCOUNT}/ca.crt")));
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(&ca_file)
            .with_context(|| format!("Cannot read Kubernetes CA {}", ca_file.display()))?
        {
            roots.add(cert.context("Invalid Kubernetes CA certificate")?)?;
        }
        let tls = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                ring_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let http = reqwest::Client::builder()
            .use_preconfigured_tls((*tls).clone())
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            http,
            tls,
            base,
            token_file,
            namespace,
        })
    }

    /// A client for no cluster, whose every call fails, for tests that never reach one.
    #[cfg(test)]
    pub fn unconfigured(namespace: String) -> Self {
        let tls = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                ring_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth(),
        );
        Self {
            http: reqwest::Client::new(),
            tls,
            base: Url::parse("https://kubernetes.invalid").unwrap(),
            token_file: PathBuf::from("/nonexistent"),
            namespace,
        }
    }

    async fn token(&self) -> Result<String> {
        Ok(tokio::fs::read_to_string(&self.token_file)
            .await
            .context("Cannot read the Kubernetes service account token")?
            .trim()
            .to_owned())
    }

    fn url(&self, kind: &str, name: Option<&str>) -> Result<Url> {
        let path = format!("api/v1/namespaces/{}/{kind}", self.namespace);
        let path = match name {
            Some(name) => format!("{path}/{name}"),
            None => path,
        };
        Ok(self.base.join(&path)?)
    }

    async fn call(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<(StatusCode, Value)> {
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.token().await?);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .context("Kubernetes API request failed")?;
        let status = response.status();
        let value = response.json::<Value>().await.unwrap_or(Value::Null);
        Ok((status, value))
    }

    /// CPU in millicores and memory in bytes now, by pod name, from the cluster's metrics
    /// API. Fails without a metrics server or permission to read it.
    pub async fn pod_usage(&self) -> Result<std::collections::HashMap<String, (i64, i64)>> {
        let url = self.base.join(&format!(
            "apis/metrics.k8s.io/v1beta1/namespaces/{}/pods",
            self.namespace
        ))?;
        let (status, value) = self.call(Method::GET, url, None).await?;
        if !status.is_success() {
            bail!("Kubernetes could not read pod metrics: {}", reason(&value));
        }
        let mut out = std::collections::HashMap::new();
        for pod in value["items"].as_array().into_iter().flatten() {
            let Some(name) = pod.pointer("/metadata/name").and_then(Value::as_str) else {
                continue;
            };
            let (mut cpu, mut memory) = (0, 0);
            for container in pod["containers"].as_array().into_iter().flatten() {
                cpu += container["usage"]["cpu"]
                    .as_str()
                    .and_then(cpu_millis)
                    .unwrap_or(0);
                memory += container["usage"]["memory"]
                    .as_str()
                    .and_then(super::quantity_bytes)
                    .unwrap_or(0) as i64;
            }
            out.insert(name.to_owned(), (cpu, memory));
        }
        Ok(out)
    }

    /// Creates an object; an existing object with the same name is not an error.
    pub async fn create(&self, kind: &str, object: &Value) -> Result<()> {
        let (status, value) = self
            .call(Method::POST, self.url(kind, None)?, Some(object))
            .await?;
        if status.is_success() || status == StatusCode::CONFLICT {
            return Ok(());
        }
        bail!("Kubernetes refused to create {kind}: {}", reason(&value))
    }

    pub async fn get(&self, kind: &str, name: &str) -> Result<Option<Value>> {
        let (status, value) = self
            .call(Method::GET, self.url(kind, Some(name))?, None)
            .await?;
        match status {
            s if s.is_success() => Ok(Some(value)),
            StatusCode::NOT_FOUND => Ok(None),
            _ => bail!("Kubernetes could not read {kind}: {}", reason(&value)),
        }
    }

    /// Deletes an object; a missing object is not an error.
    pub async fn delete(&self, kind: &str, name: &str) -> Result<()> {
        let (status, value) = self
            .call(Method::DELETE, self.url(kind, Some(name))?, None)
            .await?;
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        bail!("Kubernetes could not delete {kind}: {}", reason(&value))
    }

    /// Whether this service account may `verb` the namespaced `resource` (such as
    /// `pods` or `pods/exec`), from a SelfSubjectAccessReview.
    pub async fn allowed(&self, verb: &str, resource: &str) -> Result<bool> {
        let (resource, subresource) = resource.split_once('/').unwrap_or((resource, ""));
        let review = serde_json::json!({
            "apiVersion": "authorization.k8s.io/v1",
            "kind": "SelfSubjectAccessReview",
            "spec": {"resourceAttributes": {"namespace": self.namespace, "verb": verb, "resource": resource, "subresource": subresource}},
        });
        let url = self
            .base
            .join("apis/authorization.k8s.io/v1/selfsubjectaccessreviews")?;
        let (status, value) = self.call(Method::POST, url, Some(&review)).await?;
        if !status.is_success() {
            bail!("Kubernetes could not check access: {}", reason(&value));
        }
        Ok(value.pointer("/status/allowed").and_then(Value::as_bool) == Some(true))
    }

    pub async fn list(&self, kind: &str, selector: &str) -> Result<Vec<Value>> {
        let mut url = self.url(kind, None)?;
        url.query_pairs_mut().append_pair("labelSelector", selector);
        let (status, value) = self.call(Method::GET, url, None).await?;
        if !status.is_success() {
            bail!("Kubernetes could not list {kind}: {}", reason(&value));
        }
        Ok(value
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Runs `argv` in the pod's `sandbox` container. Output beyond OUTPUT_LIMIT keeps
    /// the newest bytes. The caller bounds how long the command may run.
    pub async fn exec(&self, pod: &str, argv: &[&str], stdin: Option<&[u8]>) -> Result<ExecOutput> {
        self.exec_limited(pod, argv, stdin, OUTPUT_LIMIT).await
    }

    /// Like `exec`, keeping up to `limit` bytes per stream.
    pub async fn exec_limited(
        &self,
        pod: &str,
        argv: &[&str],
        stdin: Option<&[u8]>,
        limit: usize,
    ) -> Result<ExecOutput> {
        let socket = self.exec_socket(pod, argv, stdin.is_some(), false).await?;
        let (mut sink, mut stream) = socket.split();
        // Input goes in while output is read: a command that writes before it has
        // read all of its input would otherwise wait on Chat, and Chat on it.
        let send = async {
            let Some(data) = stdin else {
                return Ok(());
            };
            for chunk in data.chunks(64 * 1024) {
                let mut frame = Vec::with_capacity(chunk.len() + 1);
                frame.push(0);
                frame.extend_from_slice(chunk);
                sink.send(Message::Binary(frame.into())).await?;
            }
            // v5: close stdin so `cat > file` sees end of input.
            sink.send(Message::Binary(vec![255, 0].into())).await?;
            anyhow::Ok(())
        };
        let receive = async {
            let mut output = ExecOutput::default();
            while let Some(message) = stream.next().await {
                let data = match message? {
                    Message::Binary(data) => data,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Some((&channel, payload)) = data.split_first() else {
                    continue;
                };
                match channel {
                    1 => append(&mut output.stdout, payload, &mut output.truncated, limit),
                    2 => append(&mut output.stderr, payload, &mut output.truncated, limit),
                    3 => output.exit_code = Some(exit_code(payload)),
                    _ => {}
                }
            }
            keep_end(&mut output.stdout, limit);
            keep_end(&mut output.stderr, limit);
            anyhow::Ok(output)
        };
        let (sent, output) = tokio::join!(send, receive);
        let output = output?;
        // A command that ended without taking all of its input still has its result.
        if output.exit_code.is_none() {
            sent?;
        }
        Ok(output)
    }

    /// Opens an exec session in the pod's `sandbox` container over the v5 channel
    /// protocol: channel 0 is stdin, 1 stdout, 2 stderr, 3 the exit status and 4
    /// terminal resizes. With `tty`, output arrives on stdout only.
    pub async fn exec_socket(
        &self,
        pod: &str,
        argv: &[&str],
        stdin: bool,
        tty: bool,
    ) -> Result<ExecSocket> {
        let mut url = self.url("pods", Some(pod))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid Kubernetes API URL"))?
            .push("exec");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("container", "sandbox");
            query.append_pair("stdout", "true");
            query.append_pair("stderr", if tty { "false" } else { "true" });
            if stdin {
                query.append_pair("stdin", "true");
            }
            if tty {
                query.append_pair("tty", "true");
            }
            for arg in argv {
                query.append_pair("command", arg);
            }
        }
        url.set_scheme("wss")
            .map_err(|_| anyhow::anyhow!("Invalid Kubernetes API URL"))?;
        let mut request = url.as_str().into_client_request()?;
        let headers = request.headers_mut();
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {}", self.token().await?))?,
        );
        headers.insert(
            "sec-websocket-protocol",
            HeaderValue::from_static("v5.channel.k8s.io"),
        );
        let (socket, _) = tokio::time::timeout(
            EXEC_CONNECT,
            connect_async_tls_with_config(
                request,
                None,
                false,
                Some(Connector::Rustls(self.tls.clone())),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Kubernetes did not open an exec session in time"))?
        .context("Could not open a Kubernetes exec session")?;
        Ok(socket)
    }
}

/// rustls marks this provider deprecated for its lack of post-quantum key
/// exchange, not for a flaw. Chat is built with no other, and this one is only
/// used to reach the cluster's own API server.
#[allow(deprecated)]
fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Adds output, keeping its end. The start is dropped only once the buffer is a
/// quarter over the limit, so a long output is moved a few times over instead of
/// once per piece; `keep_end` trims what is left when the output ends.
fn append(buffer: &mut Vec<u8>, data: &[u8], truncated: &mut bool, limit: usize) {
    buffer.extend_from_slice(data);
    if buffer.len() > limit {
        *truncated = true;
    }
    if buffer.len() > limit.saturating_add((limit / 4).max(64 * 1024)) {
        keep_end(buffer, limit);
    }
}

fn keep_end(buffer: &mut Vec<u8>, limit: usize) {
    if buffer.len() > limit {
        buffer.drain(..buffer.len() - limit);
    }
}

/// The v5 status channel carries a metav1.Status: Success, or NonZeroExitCode with
/// the code in details.causes.
fn exit_code(payload: &[u8]) -> i32 {
    let Ok(status) = serde_json::from_slice::<Value>(payload) else {
        return -1;
    };
    if status.get("status").and_then(Value::as_str) == Some("Success") {
        return 0;
    }
    status
        .pointer("/details/causes")
        .and_then(Value::as_array)
        .and_then(|causes| {
            causes
                .iter()
                .find(|c| c.get("reason").and_then(Value::as_str) == Some("ExitCode"))
        })
        .and_then(|c| c.get("message").and_then(Value::as_str))
        .and_then(|code| code.parse().ok())
        .unwrap_or(-1)
}

/// The namespace Chat runs in, when it runs in a cluster with a service account
/// token mounted.
pub fn own_namespace() -> Option<String> {
    env::var("KUBERNETES_SERVICE_HOST").ok()?;
    std::fs::read_to_string(format!("{SERVICE_ACCOUNT}/namespace"))
        .ok()
        .map(|ns| ns.trim().to_owned())
        .filter(|ns| !ns.is_empty())
}

/// A CPU quantity in millicores: "250m", "123456789n", "15u" or "2".
pub fn cpu_millis(quantity: &str) -> Option<i64> {
    let quantity = quantity.trim();
    let (number, scale) = match quantity.char_indices().last()? {
        (at, 'n') => (&quantity[..at], 1e-6),
        (at, 'u') => (&quantity[..at], 1e-3),
        (at, 'm') => (&quantity[..at], 1.0),
        _ => (quantity, 1000.0),
    };
    let value = number.parse::<f64>().ok()? * scale;
    (value.is_finite() && value >= 0.0).then(|| value.round() as i64)
}

fn reason(value: &Value) -> String {
    value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unexpected response")
        .chars()
        .take(300)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_status_is_read_from_the_status_channel() {
        assert_eq!(exit_code(br#"{"status":"Success"}"#), 0);
        assert_eq!(
            exit_code(br#"{"status":"Failure","reason":"NonZeroExitCode","details":{"causes":[{"reason":"ExitCode","message":"2"}]}}"#),
            2
        );
        assert_eq!(exit_code(b"not json"), -1);
    }

    #[test]
    fn output_keeps_the_newest_bytes() {
        let mut buffer = Vec::new();
        let mut truncated = false;
        append(
            &mut buffer,
            &vec![b'a'; OUTPUT_LIMIT],
            &mut truncated,
            OUTPUT_LIMIT,
        );
        append(&mut buffer, b"end", &mut truncated, OUTPUT_LIMIT);
        keep_end(&mut buffer, OUTPUT_LIMIT);
        assert!(truncated);
        assert_eq!(buffer.len(), OUTPUT_LIMIT);
        assert!(buffer.ends_with(b"end"));
    }

    /// Against a real cluster, in a pod whose `sandbox` container has sh, cat and
    /// head. With OBLETH_CHAT_KUBE_API, OBLETH_CHAT_KUBE_TOKEN_FILE and
    /// OBLETH_CHAT_KUBE_CA_FILE set as for local development:
    /// OBLETH_TEST_KUBE_POD=namespace/pod cargo test --lib -- --ignored live_exec
    #[tokio::test]
    #[ignore]
    async fn live_exec_carries_input_and_output_together() {
        let target = std::env::var("OBLETH_TEST_KUBE_POD").unwrap();
        let (namespace, pod) = target.split_once('/').unwrap();
        let kube = Kube::from_env(namespace.to_owned()).unwrap();
        let input: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let run = |argv: &'static [&'static str], stdin: Option<&'static [u8]>, limit: usize| {
            let kube = kube.clone();
            async move {
                tokio::time::timeout(
                    Duration::from_secs(60),
                    kube.exec_limited(pod, argv, stdin, limit),
                )
                .await
                .expect("the command neither finished nor failed")
                .unwrap()
            }
        };
        let input: &'static [u8] = input.leak();

        // Input comes back whole.
        let out = run(&["cat"], Some(input), input.len()).await;
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout == input && !out.truncated);

        // A command that writes a great deal before it reads any of its input: each
        // side would wait for the other if the input were sent first.
        let out = run(
            &[
                "sh",
                "-c",
                "head -c 8388608 /dev/zero; cat > /dev/null; echo read",
            ],
            Some(input),
            1024,
        )
        .await;
        assert_eq!(out.exit_code, Some(0));
        assert!(out.truncated && out.stdout.len() == 1024 && out.stdout.ends_with(b"read\n"));

        // One that ends without taking its input still has its result.
        let out = run(&["sh", "-c", "echo early; exit 3"], Some(input), 1024).await;
        assert_eq!(
            (out.exit_code, out.stdout.as_slice()),
            (Some(3), &b"early\n"[..])
        );

        // No input at all, and the two outputs apart.
        let out = run(&["sh", "-c", "echo out; echo err >&2"], None, 1024).await;
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(
            (out.stdout.as_slice(), out.stderr.as_slice()),
            (&b"out\n"[..], &b"err\n"[..])
        );
    }

    #[test]
    fn a_long_output_is_not_moved_for_every_piece() {
        // 64 MiB in small pieces against a 1 MiB limit: moving the kept megabyte for
        // each piece would copy 64 GiB.
        let (limit, piece) = (1024 * 1024, vec![b'x'; 1024]);
        let mut buffer = Vec::new();
        let mut truncated = false;
        let mut most = 0;
        for _ in 0..64 * 1024 {
            append(&mut buffer, &piece, &mut truncated, limit);
            most = most.max(buffer.len());
        }
        append(&mut buffer, b"end", &mut truncated, limit);
        keep_end(&mut buffer, limit);
        assert!(truncated && most <= limit + limit / 4 + piece.len());
        assert_eq!(buffer.len(), limit);
        assert!(buffer.ends_with(b"end"));
    }
}
