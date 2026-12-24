//! A small Chrome DevTools Protocol client over one browser-level WebSocket. Pages
//! are reached through flattened sessions: each message carries its sessionId.
use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

/// Longest a single command may take; navigation waits separately.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// What a page logs may wait for its reader up to this much; past it, more is dropped
/// and counted.
const LOGS_WAITING: usize = 8 * 1024 * 1024;
/// A single logged message larger than this is dropped unread.
const LOG_LIMIT: usize = 1024 * 1024;
/// Everything waiting together, such as requests with their bodies. A page past this
/// loses its reader, which ends what was watching it.
const WAITING: usize = 96 * 1024 * 1024;

/// One event, holding its place in what waits until it is dropped.
pub struct Event {
    value: Value,
    size: usize,
    waiting: Arc<AtomicUsize>,
}

impl std::ops::Deref for Event {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.value
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        self.waiting.fetch_sub(self.size, Ordering::Relaxed);
    }
}

/// The browser's events, read in order.
pub struct Events {
    queue: mpsc::UnboundedReceiver<Event>,
    dropped: Arc<AtomicUsize>,
}

impl Events {
    pub async fn recv(&mut self) -> Option<Event> {
        self.queue.recv().await
    }

    /// Messages of the page left out because too much was waiting, or too large.
    pub fn dropped(&self) -> usize {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The other end of [`Events`], which keeps count of what waits there.
struct Listener {
    queue: mpsc::UnboundedSender<Event>,
    waiting: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

/// Whether a message is something the page logged, told from its start alone: reading
/// one of many megabytes only to drop it is the cost this avoids.
fn logged(text: &str) -> bool {
    let start = text.get(..80).unwrap_or(text);
    [
        "\"Runtime.consoleAPICalled\"",
        "\"Runtime.exceptionThrown\"",
        "\"Log.entryAdded\"",
    ]
    .iter()
    .any(|method| start.contains(method))
}

impl Listener {
    /// Whether an event of this text is taken; a page's own messages may not be.
    fn takes(&self, text: &str) -> bool {
        let full = self.waiting.load(Ordering::Relaxed) + text.len() > LOGS_WAITING;
        if logged(text) && (text.len() > LOG_LIMIT || full) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    /// Hands an event on; false when the reader is gone or too far behind.
    fn send(&self, value: Value, size: usize) -> bool {
        let waiting = self.waiting.fetch_add(size, Ordering::Relaxed) + size;
        let event = Event {
            value,
            size,
            waiting: self.waiting.clone(),
        };
        waiting <= WAITING && self.queue.send(event).is_ok()
    }
}

pub struct Cdp {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    events: Arc<Mutex<Option<Listener>>>,
    next: AtomicU64,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Cdp {
    /// Connects to the browser's DevTools endpoint at `address` (host:port).
    pub async fn connect(http: &reqwest::Client, address: &str) -> Result<Self> {
        let version: Value = http
            .get(format!("http://{address}/json/version"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("The browser is not answering")?
            .json()
            .await
            .context("The browser sent an unreadable answer")?;
        let url = version
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("The browser did not offer a DevTools connection"))?;
        // Chromium names itself by the Host it was asked with; keep our address.
        let path = url
            .split_once("/devtools/")
            .map(|(_, path)| path)
            .ok_or_else(|| anyhow!("Unexpected DevTools address"))?;
        let (socket, _) = tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(format!("ws://{address}/devtools/{path}")),
        )
        .await
        .context("The browser connection timed out")??;
        let (mut sink, mut stream) = socket.split();
        let (out, mut outgoing) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::default();
        let events: Arc<Mutex<Option<Listener>>> = Arc::default();
        let writer = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        });
        let (reading, listeners) = (pending.clone(), events.clone());
        let reader = tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let taken = match listeners.lock().unwrap().as_ref() {
                    Some(listener) => listener.takes(text.as_str()),
                    None => !logged(text.as_str()),
                };
                if !taken {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    let waiter = reading.lock().unwrap().remove(&id);
                    if let Some(waiter) = waiter {
                        let result = match value.get("error") {
                            Some(error) => Err(error
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("DevTools error")
                                .to_owned()),
                            None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                        };
                        let _ = waiter.send(result);
                    }
                } else {
                    let mut listener = listeners.lock().unwrap();
                    let size = text.as_str().len();
                    if listener.as_ref().is_some_and(|l| !l.send(value, size)) {
                        // The reader's end closes, so it learns there is no more.
                        *listener = None;
                    }
                }
            }
            // The connection ended: fail everything still waiting.
            reading.lock().unwrap().clear();
        });
        Ok(Self {
            out,
            pending,
            events,
            next: AtomicU64::new(1),
            tasks: vec![writer, reader],
        })
    }

    /// Sends a command, to a page when `session` is given, and waits for its result.
    pub async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"id":id,"method":method,"params":params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if self
            .out
            .send(Message::Text(message.to_string().into()))
            .is_err()
        {
            self.pending.lock().unwrap().remove(&id);
            bail!("The browser connection closed");
        }
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => bail!("{method}: {error}"),
            Ok(Err(_)) => bail!("The browser connection closed"),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!("The browser did not answer {method} in time")
            }
        }
    }

    /// Events from now on. Only one receiver is kept: a later call replaces it.
    pub fn events(&self) -> Events {
        let (tx, rx) = mpsc::unbounded_channel();
        let dropped: Arc<AtomicUsize> = Arc::default();
        *self.events.lock().unwrap() = Some(Listener {
            queue: tx,
            waiting: Arc::default(),
            dropped: dropped.clone(),
        });
        Events { queue: rx, dropped }
    }

    /// Opens a flattened session on a page target.
    pub async fn attach(&self, target: &str) -> Result<String> {
        let attached = self
            .call(
                "Target.attachToTarget",
                json!({"targetId":target,"flatten":true}),
                None,
            )
            .await?;
        attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("The browser did not open the tab"))
    }

    /// Evaluates an expression in a page and returns its value.
    pub async fn eval(&self, session: &str, expression: &str) -> Result<Value> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true,"awaitPromise":true}),
                Some(session),
            )
            .await?;
        if let Some(details) = result.get("exceptionDetails") {
            let text = details
                .pointer("/exception/description")
                .or_else(|| details.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("The page script failed");
            bail!("{}", text.lines().next().unwrap_or(text));
        }
        Ok(result
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_page_that_floods_its_console_fills_no_memory() {
        let (queue, rx) = mpsc::unbounded_channel();
        let dropped: Arc<AtomicUsize> = Arc::default();
        let listener = Listener {
            queue,
            waiting: Arc::default(),
            dropped: dropped.clone(),
        };
        let mut events = Events { queue: rx, dropped };
        let log = |n: usize| {
            format!(
                "{{\"method\":\"Runtime.consoleAPICalled\",\"params\":\"{}\"}}",
                "x".repeat(n)
            )
        };
        assert!(!listener.takes(&log(LOG_LIMIT)), "one too large");
        let line = log(LOG_LIMIT / 2);
        let mut kept = 0;
        for _ in 0..100 {
            if listener.takes(&line) {
                assert!(listener.send(json!({}), line.len()));
                kept += 1;
            }
        }
        assert!(kept < 17, "{kept} kept");
        assert_eq!(events.dropped(), 1 + 100 - kept);
        // A request is never dropped while the console is full, or the page would hang.
        let request = "{\"method\":\"Fetch.requestPaused\"}";
        assert!(listener.takes(request));
        // Reading makes room again.
        for _ in 0..kept {
            events.recv().await.unwrap();
        }
        assert!(listener.takes(&line));
        // Requests with bodies past the whole limit end the reader instead.
        assert!(!listener.send(json!({}), WAITING + 1));
        assert_eq!(listener.waiting.load(Ordering::Relaxed), 0);
    }
}
