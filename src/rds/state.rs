//! Shared state written by a worker thread and read by the UI each frame.

use super::model::*;
use crate::metrics::MetricStore;
use chrono::{DateTime, Local};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Error,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub level: NoticeLevel,
    pub message: String,
    pub at: DateTime<Local>,
}

impl Notice {
    pub fn info(message: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Info, message: message.into(), at: Local::now() }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self { level: NoticeLevel::Error, message: message.into(), at: Local::now() }
    }
}

/// One row of the database list: an index plus what INFO Keyspace says about it.
#[derive(Clone, Copy, Debug)]
pub struct DatabaseRow {
    pub index: i64,
    pub keys: u64,
    pub expires: u64,
    pub avg_ttl_ms: u64,
}

/// Current key-browser page and its SCAN cursor.
#[derive(Clone, Debug, Default)]
pub struct KeyPage {
    pub rows: Vec<KeyRow>,
    /// SCAN cursor for the next page; 0 once the keyspace has been walked.
    pub cursor: u64,
    pub done: bool,
    pub scanning: bool,
    pub last_scan_ms: u64,
}

impl KeyPage {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.cursor = 0;
        self.done = false;
    }
}

pub struct ServerState {
    pub conn: ConnState,
    pub info: InfoSnapshot,
    pub metrics: MetricStore,
    pub clients: Vec<ClientInfo>,
    pub slowlog: Vec<SlowEntry>,
    pub config: Vec<ConfigEntry>,
    /// When `config` was last filled by a `CONFIG GET *`.
    pub config_loaded_at: Option<DateTime<Local>>,
    pub replicas: Vec<ReplicaInfo>,
    pub pubsub: Vec<PubSubChannel>,
    pub pubsub_patterns: i64,
    pub stream: Option<StreamInfo>,
    pub keys: KeyPage,
    pub key_detail: Option<KeyDetail>,
    pub memory: Option<MemoryAnalysis>,
    pub ttl: Option<TtlAnalysis>,
    /// Label of the long-running operation currently occupying the worker.
    pub busy: Option<String>,
    /// (done, target) progress for the running analysis; target 0 = unbounded.
    pub progress: Option<(u64, u64)>,
    pub notices: Vec<Notice>,
    pub current_db: i64,
    pub connected_at: Option<DateTime<Local>>,
    pub last_poll: Option<DateTime<Local>>,
    /// Set by the worker after writing an audit record, so the UI reloads it.
    pub audit_dirty: bool,
    /// Commands this server does not accept, mapped to the reason it gave.
    /// Managed Redis services and `rename-command` commonly remove CONFIG,
    /// SLOWLOG, CLIENT or MEMORY; the worker stops retrying those.
    pub unsupported: BTreeMap<String, String>,
    // --- settings mirrored from the UI so the worker sees live changes ---
    pub refresh_ms: u64,
    pub read_only: bool,
    pub scan_count: usize,
    pub page_size: usize,
    pub scan_delay_ms: u64,
    pub slowlog_fetch: usize,
    /// Seconds between automatic `CONFIG GET *` refreshes; 0 disables them.
    pub config_refresh_secs: u64,
}

impl ServerState {
    pub fn new(history_points: usize, refresh_ms: u64, read_only: bool, db: i64, scan_count: usize) -> Self {
        Self {
            conn: ConnState::Disconnected,
            info: InfoSnapshot::default(),
            metrics: MetricStore::new(history_points),
            clients: Vec::new(),
            slowlog: Vec::new(),
            config: Vec::new(),
            config_loaded_at: None,
            replicas: Vec::new(),
            pubsub: Vec::new(),
            pubsub_patterns: 0,
            stream: None,
            keys: KeyPage::default(),
            key_detail: None,
            memory: None,
            ttl: None,
            busy: None,
            progress: None,
            notices: Vec::new(),
            current_db: db,
            connected_at: None,
            last_poll: None,
            audit_dirty: false,
            unsupported: BTreeMap::new(),
            refresh_ms,
            read_only,
            scan_count,
            page_size: 200,
            scan_delay_ms: 5,
            slowlog_fetch: 128,
            config_refresh_secs: 0,
        }
    }

    /// Poll ticks between automatic `CONFIG GET *` refreshes, 0 when disabled.
    ///
    /// The worker counts ticks, not seconds, so the configured interval is
    /// expressed in whatever poll period the server is currently running at.
    pub fn config_refresh_ticks(&self) -> u64 {
        if self.config_refresh_secs == 0 {
            return 0;
        }
        (self.config_refresh_secs * 1000 / self.refresh_ms.max(1)).max(1)
    }

    /// Number of databases the server exposes, when it can be known.
    ///
    /// `databases` is a CONFIG parameter, not an INFO field, so it is only
    /// available where CONFIG GET is permitted. Managed services that block
    /// CONFIG also tend to expose a single database, so guessing 16 there would
    /// invent databases that cannot be selected.
    pub fn configured_database_count(&self) -> Option<i64> {
        self.config
            .iter()
            .find(|e| e.name == "databases")
            .and_then(|e| e.value.parse::<i64>().ok())
            .filter(|count| *count > 0)
    }

    /// Databases to offer in the UI: the full configured range when known,
    /// otherwise only the ones INFO reported plus the one currently selected.
    pub fn databases(&self) -> Vec<DatabaseRow> {
        let row = |index: i64| {
            let stats = self.info.keyspace.iter().find(|db| db.index == index);
            DatabaseRow {
                index,
                keys: stats.map(|db| db.keys).unwrap_or(0),
                expires: stats.map(|db| db.expires).unwrap_or(0),
                avg_ttl_ms: stats.map(|db| db.avg_ttl_ms).unwrap_or(0),
            }
        };
        match self.configured_database_count() {
            Some(count) => (0..count).map(row).collect(),
            None => {
                let mut indices: Vec<i64> = self.info.keyspace.iter().map(|db| db.index).collect();
                if !indices.contains(&self.current_db) {
                    indices.push(self.current_db);
                }
                indices.sort_unstable();
                indices.dedup();
                indices.into_iter().map(row).collect()
            }
        }
    }

    pub fn is_unsupported(&self, command: &str) -> bool {
        self.unsupported.contains_key(command)
    }

    /// Drains notices for display, keeping the newest few.
    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }
}
