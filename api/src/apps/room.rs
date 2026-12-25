//! How much memory app runs may take. What a step gave is held once, shared by the
//! steps after it, and counted for as long as anything reads it: against its run, and
//! against everything this replica's runs hold together. A run that would hold more
//! ends with a reason, where the replica running out would end every reply on it.
use serde_json::Value;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// The most one run holds of what its steps gave.
pub const RUN_BYTES: usize = 32 * 1024 * 1024;
/// The most this replica's runs hold together, with what goes out for the steps under
/// way. The deployment gives Chat 1 GB for everything it does.
const REPLICA_BYTES: usize = 256 * 1024 * 1024;
static REPLICA: Count = Count::new(REPLICA_BYTES);

struct Count {
    held: AtomicUsize,
    most: usize,
}
impl Count {
    const fn new(most: usize) -> Self {
        Self {
            held: AtomicUsize::new(0),
            most,
        }
    }
    fn take(&self, bytes: usize) -> bool {
        let held = self.held.fetch_add(bytes, Ordering::Relaxed);
        let fits = held.saturating_add(bytes) <= self.most;
        if !fits {
            self.give(bytes);
        }
        fits
    }
    fn give(&self, bytes: usize) {
        self.held.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// Which limit was reached.
#[derive(Debug, PartialEq)]
pub enum Full {
    Run,
    Replica,
}

/// The room one run has.
pub struct Room {
    run: Arc<Count>,
    all: &'static Count,
}
impl Default for Room {
    fn default() -> Self {
        Self {
            run: Arc::new(Count::new(RUN_BYTES)),
            all: &REPLICA,
        }
    }
}
impl Room {
    /// Room for something a step gave, until the share is dropped.
    pub fn keep(&self, bytes: usize) -> Result<Share, Full> {
        if !self.run.take(bytes) {
            return Err(Full::Run);
        }
        if !self.all.take(bytes) {
            self.run.give(bytes);
            return Err(Full::Replica);
        }
        Ok(Share {
            run: Some(self.run.clone()),
            all: self.all,
            bytes,
        })
    }
    /// Room for what a step sends while it is under way, which only the replica counts.
    pub fn lend(&self, bytes: usize) -> Result<Share, Full> {
        if !self.all.take(bytes) {
            return Err(Full::Replica);
        }
        Ok(Share {
            run: None,
            all: self.all,
            bytes,
        })
    }
}

/// Room taken, given back when it is dropped.
pub struct Share {
    run: Option<Arc<Count>>,
    all: &'static Count,
    bytes: usize,
}
impl Drop for Share {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            run.give(self.bytes);
        }
        self.all.give(self.bytes);
    }
}

/// What a step gave, or an input, with the room it takes.
pub struct Held {
    pub value: Value,
    /// Several for a list put together from the items of a loop.
    shares: Vec<Share>,
}
impl Held {
    pub fn new(value: Value, share: Share) -> Arc<Self> {
        Arc::new(Self {
            value,
            shares: vec![share],
        })
    }
    /// A value too small or too short-lived to count.
    pub fn free(value: Value) -> Arc<Self> {
        Arc::new(Self {
            value,
            shares: vec![],
        })
    }
    /// The results of a loop as one list, moved rather than copied: each is held by
    /// nothing else once its item has ended.
    pub fn list(results: Vec<Arc<Self>>) -> Arc<Self> {
        let mut shares = vec![];
        let values = results
            .into_iter()
            .map(|result| match Arc::try_unwrap(result) {
                Ok(held) => {
                    shares.extend(held.shares);
                    held.value
                }
                Err(shared) => shared.value.clone(),
            })
            .collect();
        Arc::new(Self {
            value: Value::Array(values),
            shares,
        })
    }
    /// The value itself, moved out when nothing else holds it.
    pub fn into_value(held: Arc<Self>) -> Value {
        Arc::try_unwrap(held).map_or_else(|held| held.value.clone(), |held| held.value)
    }
    pub fn bytes(&self) -> usize {
        self.shares.iter().map(|s| s.bytes).sum()
    }
}

/// About how much memory a value takes. Many small values take far more than their text.
pub fn weigh(value: &Value) -> usize {
    std::mem::size_of::<Value>()
        + match value {
            Value::String(text) => text.capacity(),
            Value::Array(list) => {
                list.iter().map(weigh).sum::<usize>()
                    + (list.capacity() - list.len()) * std::mem::size_of::<Value>()
            }
            // A map's entries live in nodes of eleven, at least about half full.
            Value::Object(map) => {
                let node = 11 * std::mem::size_of::<(String, Value)>();
                map.iter()
                    .map(|(k, v)| k.capacity() + weigh(v) - std::mem::size_of::<Value>())
                    .sum::<usize>()
                    + map.len().div_ceil(6) * node
            }
            _ => 0,
        }
}

/// The start of a value as JSON, without writing out the rest of it.
pub fn preview(value: &Value, most: usize) -> String {
    struct Start(Vec<u8>, usize);
    impl std::io::Write for Start {
        fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
            let fits = part.len().min(self.1 + 1 - self.0.len());
            self.0.extend_from_slice(&part[..fits]);
            // One byte past the limit tells that there is more; the rest is not wanted.
            if self.0.len() > self.1 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            Ok(part.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut start = Start(Vec::new(), most);
    if serde_json::to_writer(&mut start, value).is_ok() {
        return String::from_utf8(start.0).unwrap_or_default();
    }
    start.0.truncate(most);
    let whole = std::str::from_utf8(&start.0).map_or_else(|e| e.valid_up_to(), str::len);
    start.0.truncate(whole);
    format!("{}…", String::from_utf8(start.0).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn room(run: usize, all: &'static Count) -> Room {
        Room {
            run: Arc::new(Count::new(run)),
            all,
        }
    }

    #[test]
    fn room_is_counted_for_the_run_and_the_replica_and_given_back() {
        static ALL: Count = Count::new(150);
        let (one, other) = (room(100, &ALL), room(100, &ALL));
        let kept = one.keep(80).unwrap();
        assert_eq!(one.keep(30).err(), Some(Full::Run));
        assert_eq!(other.keep(80).err(), Some(Full::Replica));
        // What was refused is not left counted anywhere.
        let theirs = other.keep(70).unwrap();
        drop(kept);
        // What a step sends is not its run's to hold.
        let sent = other.lend(80).unwrap();
        assert_eq!(one.lend(1).err(), Some(Full::Replica));
        drop((theirs, sent));
        assert_eq!(ALL.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_loops_results_move_into_its_list_with_their_room() {
        static ALL: Count = Count::new(1000);
        let room = room(1000, &ALL);
        let text = "a".repeat(100);
        let at = text.as_ptr();
        let one = Held::new(json!(null), room.keep(5).unwrap());
        let two = Held::new(Value::String(text), room.keep(200).unwrap());
        let list = Held::list(vec![one, two]);
        assert_eq!(list.bytes(), 205);
        assert_eq!(list.value[1].as_str().unwrap().as_ptr(), at);
        drop(list);
        assert_eq!(ALL.held.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_value_weighs_what_it_takes_in_memory() {
        assert!(weigh(&json!("a".repeat(5000))) >= 5000);
        // Two characters of text each, and a whole value in memory.
        let numbers: Value = serde_json::from_str(&format!("[{}1]", "1,".repeat(999))).unwrap();
        assert!(weigh(&numbers) >= 1000 * std::mem::size_of::<Value>());
        assert!(weigh(&json!({"a": 1})) > 11 * std::mem::size_of::<Value>());
    }

    #[test]
    fn a_preview_stops_early_and_never_inside_a_character() {
        assert_eq!(preview(&json!({"a": [1, "b"]}), 100), r#"{"a":[1,"b"]}"#);
        assert_eq!(preview(&json!("abc"), 5), "\"abc\"");
        assert_eq!(preview(&json!("abcd"), 5), "\"abcd…");
        assert_eq!(preview(&json!("aéé"), 5), "\"aé…");
        assert_eq!(preview(&json!("aéé"), 4), "\"aé…");
        assert_eq!(preview(&json!("aéé"), 3), "\"a…");
    }
}
