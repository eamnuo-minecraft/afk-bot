use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) type Shared = Arc<Mutex<Tracker>>;

pub(super) struct Tracker {
    path: PathBuf,
    totals: BTreeMap<String, Duration>,
    active: HashMap<usize, String>,
    last: Instant,
    error: Option<String>,
    writable: bool,
    dirty: bool,
}

impl Tracker {
    pub fn load(path: PathBuf) -> Self {
        let result = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.to_string()),
        };
        let writable = result.is_ok();
        let error = result.as_ref().err().cloned();
        Self {
            path,
            totals: result.unwrap_or_default(),
            active: HashMap::new(),
            last: Instant::now(),
            error,
            writable,
            dirty: false,
        }
    }

    fn accrue(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last);
        // Count the union of connected intervals, not the sum across accounts.
        for server in self.active.values().collect::<HashSet<_>>() {
            let total = self.totals.entry(server.clone()).or_default();
            *total = total.saturating_add(elapsed);
            self.dirty = true;
        }
        self.last = now;
    }

    fn transition(&mut self, id: usize, server: Option<String>, now: Instant) {
        self.accrue(now);
        if let Some(server) = server {
            self.active.insert(id, server);
        } else {
            self.active.remove(&id);
        }
    }

    pub fn checkpoint(&mut self) {
        self.accrue(Instant::now());
        if !self.writable || !self.dirty {
            return;
        }
        match super::save_json(&self.path, &self.totals) {
            Ok(()) => {
                self.dirty = false;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub fn label(&self, server: &str) -> String {
        if let Some(error) = &self.error {
            return format!("접속시간 기록 오류: {error}");
        }
        let Ok(server) = super::server_target(server) else {
            return "서버 누적 접속시간: —".into();
        };
        let key = super::server_key(&server);
        let mut total = self.totals.get(&key).copied().unwrap_or_default();
        if self.active.values().any(|s| s == &key) {
            total = total.saturating_add(self.last.elapsed());
        }
        let seconds = total.as_secs();
        format!(
            "서버 누적 접속시간: {}시간 {:02}분 {:02}초",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

// Owned by the network future, so cancellation, deletion and window close all
// close the interval even when the UI no longer consumes worker events.
pub(super) struct Connection {
    tracker: Shared,
    id: usize,
    server: String,
}
impl Connection {
    pub fn new(tracker: Shared, id: usize, server: &str) -> Self {
        Self {
            tracker,
            id,
            server: super::server_key(server),
        }
    }
    pub fn status(&self, status: &str) {
        let mut tracker = self.tracker.lock().unwrap();
        let server = (status == rapidbot_afk::CONNECTED_STATUS).then(|| self.server.clone());
        tracker.transition(self.id, server, Instant::now());
        tracker.checkpoint();
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        let mut tracker = self.tracker.lock().unwrap();
        tracker.transition(self.id, None, Instant::now());
        tracker.checkpoint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlapping_accounts_servers_reconnect_and_restart() {
        let path = std::env::temp_dir().join(format!("uptime-{}.json", uuid::Uuid::new_v4()));
        let mut t = Tracker::load(path.clone());
        let start = t.last;
        let at = |seconds| start + Duration::from_secs(seconds);
        t.transition(0, Some("a:25565".into()), at(0));
        t.transition(1, Some("a:25565".into()), at(10));
        t.transition(2, Some("b:25565".into()), at(15));
        t.transition(0, None, at(20));
        t.transition(1, None, at(30));
        t.transition(2, None, at(40));
        t.transition(0, Some("a:25565".into()), at(50));
        t.transition(0, None, at(55));
        t.checkpoint();
        let restored = Tracker::load(path.clone());
        assert_eq!(restored.totals["a:25565"], Duration::from_secs(35));
        assert_eq!(restored.totals["b:25565"], Duration::from_secs(25));
        assert!(restored.active.is_empty());
        assert!(restored.label("A").contains("35초"));
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn cancellation_closes_interval_and_corrupt_file_is_preserved() {
        let path = std::env::temp_dir().join(format!("uptime-{}.json", uuid::Uuid::new_v4()));
        let tracker = Arc::new(Mutex::new(Tracker::load(path.clone())));
        {
            let connection = Connection::new(tracker.clone(), 0, "Example.org:25565");
            connection.status(rapidbot_afk::CONNECTED_STATUS);
            assert_eq!(tracker.lock().unwrap().active.len(), 1);
        }
        assert!(tracker.lock().unwrap().active.is_empty());
        assert!(path.exists());
        std::fs::write(&path, b"invalid").unwrap();
        let mut corrupt = Tracker::load(path.clone());
        corrupt.transition(0, Some("a".into()), Instant::now());
        corrupt.checkpoint();
        assert!(corrupt.label("a").contains("오류"));
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
        std::fs::remove_file(path).unwrap();
    }
}
