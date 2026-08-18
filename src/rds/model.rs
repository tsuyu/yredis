//! Plain data shared between the Redis worker thread and the UI.

use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ConnState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Failed(String),
}

impl ConnState {
    pub fn is_connected(&self) -> bool {
        matches!(self, ConnState::Connected)
    }

    pub fn label(&self) -> String {
        match self {
            ConnState::Disconnected => "Disconnected".into(),
            ConnState::Connecting => "Connecting".into(),
            ConnState::Connected => "Connected".into(),
            ConnState::Failed(e) => format!("Error: {e}"),
        }
    }
}

/// Parsed `INFO all` plus values derived across polls.
#[derive(Clone, Debug, Default)]
pub struct InfoSnapshot {
    /// Raw field map, section headers dropped (`used_memory`, `role`, ...).
    pub fields: BTreeMap<String, String>,
    /// Raw text, kept for the "server information" view.
    pub raw: String,
    pub keyspace: Vec<KeyspaceDb>,
    pub commandstats: Vec<CommandStat>,
    pub latencystats: BTreeMap<String, f64>,
}

impl InfoSnapshot {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    pub fn num(&self, key: &str) -> Option<f64> {
        self.fields.get(key).and_then(|v| v.parse::<f64>().ok())
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.fields.get(key).and_then(|v| v.parse::<i64>().ok())
    }

    pub fn text(&self, key: &str) -> &str {
        self.get(key).unwrap_or("-")
    }

    pub fn total_keys(&self) -> u64 {
        self.keyspace.iter().map(|db| db.keys).sum()
    }

    /// `keyspace_hits / (hits + misses)`, 0..1. `None` when no lookups yet.
    pub fn hit_rate(&self) -> Option<f64> {
        let hits = self.num("keyspace_hits")?;
        let misses = self.num("keyspace_misses")?;
        if hits + misses <= 0.0 {
            return None;
        }
        Some(hits / (hits + misses))
    }

    pub fn maxmemory(&self) -> Option<f64> {
        self.num("maxmemory").filter(|v| *v > 0.0)
    }

    /// Used memory as a fraction of `maxmemory`, when a limit is configured.
    pub fn memory_ratio(&self) -> Option<f64> {
        Some(self.num("used_memory")? / self.maxmemory()?)
    }

    pub fn role(&self) -> &str {
        self.text("role")
    }
}

#[derive(Clone, Debug)]
pub struct KeyspaceDb {
    pub index: i64,
    pub keys: u64,
    pub expires: u64,
    pub avg_ttl_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CommandStat {
    pub command: String,
    pub calls: u64,
    pub usec: u64,
    pub usec_per_call: f64,
    pub rejected: u64,
    pub failed: u64,
    /// Calls per second, derived from the delta between polls.
    pub rate: f64,
    /// Share of total calls/sec across all commands, 0..1.
    pub share: f64,
}

#[derive(Clone, Debug, Default)]
pub struct SlowEntry {
    pub id: i64,
    pub timestamp: i64,
    pub duration_us: i64,
    pub command: String,
    pub args: String,
    pub client_addr: String,
    pub client_name: String,
}

impl SlowEntry {
    pub fn duration_ms(&self) -> f64 {
        self.duration_us as f64 / 1000.0
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClientInfo {
    pub id: i64,
    pub addr: String,
    pub name: String,
    pub db: i64,
    pub age_secs: i64,
    pub idle_secs: i64,
    pub flags: String,
    pub cmd: String,
    /// `qbuf`, current query buffer size in bytes.
    pub input_buffer: i64,
    /// `omem`, output buffer memory in bytes.
    pub output_buffer: i64,
    pub sub: i64,
    pub psub: i64,
    pub multi: i64,
    pub resp: String,
}

impl ClientInfo {
    pub fn ip(&self) -> &str {
        self.addr.rsplit_once(':').map(|(ip, _)| ip).unwrap_or(&self.addr)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyType {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
    Json,
    Other,
    None,
}

impl KeyType {
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "string" => KeyType::String,
            "hash" => KeyType::Hash,
            "list" => KeyType::List,
            "set" => KeyType::Set,
            "zset" => KeyType::ZSet,
            "stream" => KeyType::Stream,
            "rejson-rl" | "json" => KeyType::Json,
            "none" => KeyType::None,
            _ => KeyType::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            KeyType::String => "STRING",
            KeyType::Hash => "HASH",
            KeyType::List => "LIST",
            KeyType::Set => "SET",
            KeyType::ZSet => "ZSET",
            KeyType::Stream => "STREAM",
            KeyType::Json => "JSON",
            KeyType::Other => "OTHER",
            KeyType::None => "MISSING",
        }
    }

    /// Redis `TYPE` argument for `SCAN ... TYPE`.
    pub fn scan_arg(self) -> Option<&'static str> {
        match self {
            KeyType::String => Some("string"),
            KeyType::Hash => Some("hash"),
            KeyType::List => Some("list"),
            KeyType::Set => Some("set"),
            KeyType::ZSet => Some("zset"),
            KeyType::Stream => Some("stream"),
            _ => None,
        }
    }
}

/// One row in the key browser. Memory and TTL are filled in per page.
#[derive(Clone, Debug)]
pub struct KeyRow {
    pub key: String,
    pub key_type: KeyType,
    /// -1 = no expiry, -2 = missing, otherwise seconds.
    pub ttl_secs: i64,
    /// -1 when MEMORY USAGE is unavailable on the server.
    pub memory_bytes: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySort {
    Key,
    Ttl,
    Memory,
}

/// Paged value of the inspected key.
#[derive(Clone, Debug)]
pub enum KeyValue {
    /// Chunk of a string value plus its total length in bytes.
    StringChunk { chunk: String, offset: usize, total_len: usize, binary: bool },
    /// Cursor-paged key/value chunk (HSCAN). `cursor` 0 means the walk is done.
    Pairs { items: Vec<(String, String)>, cursor: u64 },
    /// Index-paged elements (LRANGE), starting at `start`.
    Items { items: Vec<String>, start: i64 },
    /// Cursor-paged elements (SSCAN). Cursors are opaque and cannot be stepped
    /// backwards, so the viewer only offers next and restart.
    ScanItems { items: Vec<String>, cursor: u64 },
    Scored { items: Vec<(String, f64)>, start: i64 },
    StreamEntries { items: Vec<(String, Vec<(String, String)>)> },
    Unsupported(String),
}

#[derive(Clone, Debug)]
pub struct KeyDetail {
    pub key: String,
    pub db: i64,
    pub key_type: KeyType,
    pub encoding: String,
    pub memory_bytes: i64,
    pub ttl_secs: i64,
    /// Element count: strlen, hlen, llen, scard, zcard or xlen.
    pub size: i64,
    pub value: KeyValue,
    /// True when only part of the value was fetched.
    pub truncated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PrefixUsage {
    pub prefix: String,
    pub keys: u64,
    pub bytes: u64,
}

/// Result of the sampled memory scan (spec section 8).
#[derive(Clone, Debug, Default)]
pub struct MemoryAnalysis {
    pub db: i64,
    pub sampled_keys: u64,
    pub total_keys_in_db: u64,
    pub sampled_bytes: u64,
    pub prefixes: Vec<PrefixUsage>,
    pub largest: Vec<KeyRow>,
    pub avg_key_bytes: f64,
    pub finished_at: Option<chrono::DateTime<chrono::Local>>,
    /// True when the scan covered every key in the database.
    pub complete: bool,
}

impl MemoryAnalysis {
    /// Scales sampled bytes up to the whole keyspace. Only meaningful for
    /// incomplete scans, and always labelled as an estimate in the UI.
    pub fn extrapolation_factor(&self) -> f64 {
        if self.sampled_keys == 0 || self.total_keys_in_db == 0 {
            return 1.0;
        }
        self.total_keys_in_db as f64 / self.sampled_keys as f64
    }
}

/// Result of the sampled TTL scan (spec section 7).
#[derive(Clone, Debug, Default)]
pub struct TtlAnalysis {
    pub db: i64,
    pub sampled_keys: u64,
    pub total_keys_in_db: u64,
    pub expiring_under_1m: u64,
    pub expiring_under_5m: u64,
    pub expiring_under_1h: u64,
    pub expiring_over_1h: u64,
    pub no_expiry: u64,
    pub avg_ttl_secs: f64,
    /// Per-prefix counts: (prefix, keys, keys without TTL).
    pub by_prefix: Vec<(String, u64, u64)>,
    pub finished_at: Option<chrono::DateTime<chrono::Local>>,
    pub complete: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ReplicaInfo {
    pub ip: String,
    pub port: u16,
    pub state: String,
    pub offset: i64,
    pub lag_secs: i64,
}

#[derive(Clone, Debug, Default)]
pub struct PubSubChannel {
    pub name: String,
    pub subscribers: i64,
}

#[derive(Clone, Debug, Default)]
pub struct StreamGroup {
    pub name: String,
    pub consumers: i64,
    pub pending: i64,
    pub last_delivered: String,
    pub lag: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct StreamInfo {
    pub key: String,
    pub length: i64,
    pub first_id: String,
    pub last_id: String,
    pub groups: Vec<StreamGroup>,
}

/// One `CONFIG GET` entry with its grouping.
#[derive(Clone, Debug)]
pub struct ConfigEntry {
    pub name: String,
    pub value: String,
    pub group: ConfigGroup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigGroup {
    General,
    Memory,
    Network,
    Persistence,
    Security,
    Replication,
    Clients,
    Logging,
    Cluster,
}

impl ConfigGroup {
    pub const ALL: [ConfigGroup; 9] = [
        ConfigGroup::General,
        ConfigGroup::Memory,
        ConfigGroup::Network,
        ConfigGroup::Persistence,
        ConfigGroup::Security,
        ConfigGroup::Replication,
        ConfigGroup::Clients,
        ConfigGroup::Logging,
        ConfigGroup::Cluster,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ConfigGroup::General => "General",
            ConfigGroup::Memory => "Memory",
            ConfigGroup::Network => "Network",
            ConfigGroup::Persistence => "Persistence",
            ConfigGroup::Security => "Security",
            ConfigGroup::Replication => "Replication",
            ConfigGroup::Clients => "Clients",
            ConfigGroup::Logging => "Logging",
            ConfigGroup::Cluster => "Cluster",
        }
    }

    /// Classifies a config parameter by name. First match wins, so the table is
    /// ordered from most to least specific.
    pub fn classify(name: &str) -> Self {
        const RULES: &[(&str, ConfigGroup)] = &[
            ("maxmemory", ConfigGroup::Memory),
            ("lazyfree", ConfigGroup::Memory),
            ("defrag", ConfigGroup::Memory),
            ("append", ConfigGroup::Persistence),
            ("aof", ConfigGroup::Persistence),
            ("save", ConfigGroup::Persistence),
            ("rdb", ConfigGroup::Persistence),
            ("dbfilename", ConfigGroup::Persistence),
            ("repl", ConfigGroup::Replication),
            ("replica", ConfigGroup::Replication),
            ("slave", ConfigGroup::Replication),
            ("master", ConfigGroup::Replication),
            ("cluster", ConfigGroup::Cluster),
            ("acl", ConfigGroup::Security),
            ("requirepass", ConfigGroup::Security),
            ("tls", ConfigGroup::Security),
            ("protected-mode", ConfigGroup::Security),
            ("rename-", ConfigGroup::Security),
            ("maxclients", ConfigGroup::Clients),
            ("client", ConfigGroup::Clients),
            ("timeout", ConfigGroup::Clients),
            ("syslog", ConfigGroup::Logging),
            ("log", ConfigGroup::Logging),
            ("crash-", ConfigGroup::Logging),
            ("bind", ConfigGroup::Network),
            ("port", ConfigGroup::Network),
            ("tcp", ConfigGroup::Network),
            ("socket", ConfigGroup::Network),
            ("io-threads", ConfigGroup::Network),
            ("proto-max", ConfigGroup::Network),
        ];
        for (needle, group) in RULES {
            if name.contains(needle) {
                return *group;
            }
        }
        ConfigGroup::General
    }
}

/// Parameters that only take effect after a Redis restart.
pub fn config_needs_restart(name: &str) -> bool {
    const RESTART: &[&str] = &[
        "port",
        "bind",
        "unixsocket",
        "daemonize",
        "databases",
        "logfile",
        "io-threads",
        "cluster-enabled",
        "tls-port",
        "pidfile",
        "supervised",
    ];
    RESTART.contains(&name)
}

/// Parameters whose change carries real operational risk, so the UI requires an
/// extra confirmation before writing them.
pub fn config_is_dangerous(name: &str) -> bool {
    const DANGEROUS: &[&str] = &[
        "maxmemory",
        "maxmemory-policy",
        "appendonly",
        "save",
        "requirepass",
        "protected-mode",
        "bind",
        "port",
        "replicaof",
        "slaveof",
        "cluster-enabled",
        "stop-writes-on-bgsave-error",
        "maxclients",
        "timeout",
        "dir",
        "dbfilename",
        "appendfilename",
    ];
    DANGEROUS.contains(&name) || name.starts_with("tls-") || name.starts_with("rename-")
}
