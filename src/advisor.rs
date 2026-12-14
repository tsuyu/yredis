//! Performance advisor (spec sections 17, 24, 26).
//!
//! Every finding states the evidence it was derived from. Recommendations are
//! recommendations: the advisor never changes configuration or keys by itself.

use crate::rds::ServerState;
use crate::util::{fmt_bytes, fmt_count};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Ok,
    Info,
    Warn,
    Critical,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Ok => "OK",
            Severity::Info => "INFO",
            Severity::Warn => "WARN",
            Severity::Critical => "HIGH",
        }
    }
}

/// Where the "investigate" button should take the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Investigate {
    Memory,
    Keys,
    Slowlog,
    Clients,
    Config,
    Persistence,
    Replication,
    Ttl,
    Host,
    None,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub area: String,
    pub severity: Severity,
    /// One-line status shown in the summary table.
    pub headline: String,
    /// The measured values the verdict came from.
    pub evidence: Vec<String>,
    /// What the operator could do about it, phrased as a suggestion.
    pub recommendation: String,
    pub investigate: Investigate,
}

impl Finding {
    fn new(
        area: &str,
        severity: Severity,
        headline: impl Into<String>,
        investigate: Investigate,
    ) -> Self {
        Self {
            area: area.to_string(),
            severity,
            headline: headline.into(),
            evidence: Vec::new(),
            recommendation: String::new(),
            investigate,
        }
    }

    fn evidence(mut self, line: impl Into<String>) -> Self {
        self.evidence.push(line.into());
        self
    }

    fn advise(mut self, text: impl Into<String>) -> Self {
        self.recommendation = text.into();
        self
    }
}

/// Thresholds the operator can tune from the advisor panel.
#[derive(Clone, Copy, Debug)]
pub struct AdvisorThresholds {
    pub memory_warn: f64,
    pub memory_critical: f64,
    pub hit_rate_warn: f64,
    pub fragmentation_warn: f64,
    pub slow_ms: f64,
    pub large_key_bytes: i64,
    pub idle_client_secs: i64,
    pub client_buffer_bytes: i64,
    pub replica_lag_secs: i64,
}

impl Default for AdvisorThresholds {
    fn default() -> Self {
        Self {
            memory_warn: 0.80,
            memory_critical: 0.90,
            hit_rate_warn: 90.0,
            fragmentation_warn: 1.5,
            slow_ms: 10.0,
            large_key_bytes: 10 * 1024 * 1024,
            idle_client_secs: 3600,
            client_buffer_bytes: 1024 * 1024,
            replica_lag_secs: 10,
        }
    }
}

/// Runs every check against the latest snapshot. Ordered most severe first.
pub fn analyze(state: &ServerState, t: &AdvisorThresholds) -> Vec<Finding> {
    let info = &state.info;
    let mut findings = Vec::new();

    // --- memory pressure -------------------------------------------------
    findings.push(match info.memory_ratio() {
        Some(ratio) if ratio >= t.memory_critical => Finding::new(
            "Memory pressure",
            Severity::Critical,
            format!("{:.0}% of maxmemory", ratio * 100.0),
            Investigate::Memory,
        )
        .evidence(format!(
            "used_memory {} of maxmemory {}",
            fmt_bytes(info.num("used_memory").unwrap_or(0.0)),
            fmt_bytes(info.maxmemory().unwrap_or(0.0))
        ))
        .evidence(format!("maxmemory-policy {}", info.text("maxmemory_policy")))
        .advise(
            "Check the largest keys and prefixes before raising maxmemory. If the policy is \
             noeviction, writes will start failing once the limit is reached.",
        ),
        Some(ratio) if ratio >= t.memory_warn => Finding::new(
            "Memory pressure",
            Severity::Warn,
            format!("{:.0}% of maxmemory", ratio * 100.0),
            Investigate::Memory,
        )
        .evidence(format!(
            "used_memory {} of maxmemory {}",
            fmt_bytes(info.num("used_memory").unwrap_or(0.0)),
            fmt_bytes(info.maxmemory().unwrap_or(0.0))
        ))
        .advise("Review memory by prefix and TTL coverage while there is still headroom."),
        Some(ratio) => Finding::new(
            "Memory pressure",
            Severity::Ok,
            format!("{:.0}% of maxmemory", ratio * 100.0),
            Investigate::Memory,
        ),
        None => Finding::new("Memory pressure", Severity::Info, "no maxmemory limit set", Investigate::Config)
            .evidence(format!("used_memory {}", fmt_bytes(info.num("used_memory").unwrap_or(0.0))))
            .advise(
                "Without maxmemory, Redis grows until the host runs out of RAM. Consider setting \
                 maxmemory and an eviction policy that matches the workload.",
            ),
    });

    // --- fragmentation ---------------------------------------------------
    if let Some(frag) = info.num("mem_fragmentation_ratio") {
        let used = info.num("used_memory").unwrap_or(0.0);
        let rss = info.num("used_memory_rss").unwrap_or(0.0);
        findings.push(if frag >= t.fragmentation_warn && used > 64.0 * 1024.0 * 1024.0 {
            Finding::new(
                "Fragmentation",
                Severity::Warn,
                format!("ratio {frag:.2}"),
                Investigate::Memory,
            )
            .evidence(format!("used_memory {} / rss {}", fmt_bytes(used), fmt_bytes(rss)))
            .evidence(format!("allocator {}", info.text("mem_allocator")))
            .advise(
                "RSS is well above the dataset size. activedefrag can help with jemalloc; a \
                 restart during a maintenance window also resets fragmentation.",
            )
        } else if frag < 1.0 {
            Finding::new(
                "Fragmentation",
                Severity::Warn,
                format!("ratio {frag:.2} - memory is swapping"),
                Investigate::Host,
            )
            .evidence(format!("used_memory {} / rss {}", fmt_bytes(used), fmt_bytes(rss)))
            .advise("A ratio below 1.0 means part of the dataset is on disk. Check host memory pressure.")
        } else {
            Finding::new("Fragmentation", Severity::Ok, format!("ratio {frag:.2}"), Investigate::Memory)
        });
    }

    // --- hit rate --------------------------------------------------------
    findings.push(match info.hit_rate() {
        Some(rate) if rate * 100.0 < t.hit_rate_warn => Finding::new(
            "Hit rate",
            Severity::Warn,
            format!("{:.1}%", rate * 100.0),
            Investigate::Keys,
        )
        .evidence(format!(
            "keyspace_hits {} / keyspace_misses {}",
            fmt_count(info.num("keyspace_hits").unwrap_or(0.0)),
            fmt_count(info.num("keyspace_misses").unwrap_or(0.0))
        ))
        .advise(
            "A low hit rate can be normal for a queue or job store. For a cache, check whether \
             TTLs expire sooner than the data is re-read, or whether keys are evicted early.",
        ),
        Some(rate) => Finding::new("Hit rate", Severity::Ok, format!("{:.1}%", rate * 100.0), Investigate::Keys),
        None => Finding::new("Hit rate", Severity::Info, "no lookups recorded", Investigate::Keys),
    });

    // --- evictions -------------------------------------------------------
    let evicted = info.num("evicted_keys").unwrap_or(0.0);
    let evict_rate = state.metrics.last("evicted_rate").unwrap_or(0.0);
    findings.push(if evict_rate > 0.0 {
        Finding::new(
            "Evictions",
            Severity::Critical,
            format!("{evict_rate:.0} keys/s being evicted"),
            Investigate::Memory,
        )
        .evidence(format!("evicted_keys {} total", fmt_count(evicted)))
        .evidence(format!("maxmemory-policy {}", info.text("maxmemory_policy")))
        .advise("Redis is at its memory limit and dropping data to accept writes. Confirm the eviction policy is the intended one, then look at the largest prefixes.")
    } else if evicted > 0.0 {
        Finding::new("Evictions", Severity::Warn, format!("{} keys evicted since start", fmt_count(evicted)), Investigate::Memory)
            .evidence(format!("evicted_keys {}", fmt_count(evicted)))
            .advise("No evictions right now, but the instance has hit its limit before.")
    } else {
        Finding::new("Evictions", Severity::Ok, "none", Investigate::Memory)
    });

    // --- blocked / rejected clients --------------------------------------
    let blocked = info.num("blocked_clients").unwrap_or(0.0);
    let rejected = info.num("rejected_connections").unwrap_or(0.0);
    findings.push(if blocked > 0.0 {
        Finding::new("Blocked clients", Severity::Warn, format!("{blocked:.0} blocked"), Investigate::Clients)
            .evidence(format!("blocked_clients {blocked:.0}"))
            .advise("Clients are waiting in BLPOP/BRPOP/XREAD or WAIT. Expected for queue workers; unexpected spikes point at a stalled producer.")
    } else {
        Finding::new("Blocked clients", Severity::Ok, "0", Investigate::Clients)
    });
    if rejected > 0.0 {
        findings.push(
            Finding::new("Rejected connections", Severity::Warn, format!("{} rejected", fmt_count(rejected)), Investigate::Clients)
                .evidence(format!("rejected_connections {}", fmt_count(rejected)))
                .evidence(format!("connected_clients {} / maxclients {}", info.text("connected_clients"), info.text("maxclients")))
                .advise("Connections were refused, usually because maxclients was reached. Check for client-side connection leaks before raising the limit."),
        );
    }

    // --- slow commands ---------------------------------------------------
    let slow: Vec<_> = state
        .slowlog
        .iter()
        .filter(|entry| entry.duration_ms() >= t.slow_ms)
        .collect();
    findings.push(if !slow.is_empty() {
        let worst = slow.iter().max_by(|a, b| a.duration_us.cmp(&b.duration_us)).unwrap();
        let severity = if worst.duration_ms() >= t.slow_ms * 10.0 { Severity::Critical } else { Severity::Warn };
        Finding::new(
            "Slow commands",
            severity,
            format!("{} over {:.0} ms", slow.len(), t.slow_ms),
            Investigate::Slowlog,
        )
        .evidence(format!("slowest: {} took {:.1} ms", worst.command, worst.duration_ms()))
        .evidence(format!("slowlog-log-slower-than {}", info.text("slowlog_log_slower_than")))
        .advise("Redis is single threaded, so one slow command delays every other client. Look for O(N) commands over large collections (HGETALL, ZRANGE, KEYS, SMEMBERS) and long EVAL scripts.")
    } else {
        Finding::new("Slow commands", Severity::Ok, "none over threshold", Investigate::Slowlog)
    });

    // --- large keys ------------------------------------------------------
    if let Some(memory) = &state.memory {
        let large: Vec<_> = memory
            .largest
            .iter()
            .filter(|row| row.memory_bytes >= t.large_key_bytes)
            .collect();
        findings.push(if !large.is_empty() {
            let mut finding = Finding::new(
                "Large keys",
                Severity::Warn,
                format!("{}", large.len()),
                Investigate::Memory,
            )
            .advise("Large keys make every operation on them slow and can block the server. Consider splitting them into smaller keys or moving to a hash/stream layout.");
            for row in large.iter().take(3) {
                finding = finding.evidence(format!(
                    "{} - {} ({})",
                    row.key,
                    fmt_bytes(row.memory_bytes as f64),
                    row.key_type.label()
                ));
            }
            finding
        } else {
            Finding::new(
                "Large keys",
                Severity::Ok,
                format!("none over {}", fmt_bytes(t.large_key_bytes as f64)),
                Investigate::Memory,
            )
            .evidence(format!("sampled {} keys", fmt_count(memory.sampled_keys as f64)))
        });
    } else {
        findings.push(
            Finding::new("Large keys", Severity::Info, "not analyzed yet", Investigate::Memory)
                .advise("Run the memory analyzer to sample the keyspace."),
        );
    }

    // --- TTL coverage ----------------------------------------------------
    if let Some(ttl) = &state.ttl {
        let ratio = if ttl.sampled_keys > 0 {
            ttl.no_expiry as f64 / ttl.sampled_keys as f64
        } else {
            0.0
        };
        findings.push(if ratio > 0.5 && ttl.no_expiry > 1000 {
            Finding::new(
                "TTL coverage",
                Severity::Warn,
                format!("{:.0}% of sampled keys never expire", ratio * 100.0),
                Investigate::Ttl,
            )
            .evidence(format!("{} of {} sampled keys have no TTL", fmt_count(ttl.no_expiry as f64), fmt_count(ttl.sampled_keys as f64)))
            .advise("Review whether these keys are meant to persist. Keys without a TTL under an eviction policy of volatile-* can never be evicted.")
        } else {
            Finding::new("TTL coverage", Severity::Ok, format!("{:.0}% without TTL", ratio * 100.0), Investigate::Ttl)
        });
    }

    // --- client buffers and idle connections -----------------------------
    let fat_buffers: Vec<_> = state
        .clients
        .iter()
        .filter(|c| c.output_buffer >= t.client_buffer_bytes)
        .collect();
    if !fat_buffers.is_empty() {
        let worst = fat_buffers.iter().max_by_key(|c| c.output_buffer).unwrap();
        findings.push(
            Finding::new("Client buffers", Severity::Warn, format!("{} clients over {}", fat_buffers.len(), fmt_bytes(t.client_buffer_bytes as f64)), Investigate::Clients)
                .evidence(format!("largest: {} ({}) omem {}", worst.addr, worst.name, fmt_bytes(worst.output_buffer as f64)))
                .advise("Output buffers grow when a client reads slower than Redis writes, often a MONITOR session, a pub/sub subscriber, or a replica. Check client-output-buffer-limit."),
        );
    }
    let idle: Vec<_> = state
        .clients
        .iter()
        .filter(|c| c.idle_secs >= t.idle_client_secs)
        .collect();
    if idle.len() > 10 {
        findings.push(
            Finding::new("Idle clients", Severity::Info, format!("{} idle over {}s", idle.len(), t.idle_client_secs), Investigate::Clients)
                .evidence(format!("connected_clients {}", info.text("connected_clients")))
                .advise("Many long-idle connections usually mean an oversized client-side pool. Harmless unless maxclients is close."),
        );
    }

    // --- persistence -----------------------------------------------------
    let rdb_status = info.text("rdb_last_bgsave_status");
    let aof_status = info.text("aof_last_write_status");
    let aof_enabled = info.int("aof_enabled").unwrap_or(0) == 1;
    if rdb_status != "ok" && rdb_status != "-" {
        findings.push(
            Finding::new("RDB persistence", Severity::Critical, format!("last bgsave {rdb_status}"), Investigate::Persistence)
                .evidence(format!("rdb_changes_since_last_save {}", info.text("rdb_changes_since_last_save")))
                .advise("A failed background save usually means no disk space or no write permission on dir. With stop-writes-on-bgsave-error yes, Redis refuses writes until this clears."),
        );
    }
    if aof_enabled && aof_status != "ok" && aof_status != "-" {
        findings.push(
            Finding::new("AOF persistence", Severity::Critical, format!("last write {aof_status}"), Investigate::Persistence)
                .evidence(format!("aof_last_bgrewrite_status {}", info.text("aof_last_bgrewrite_status")))
                .advise("Check disk space and the Redis error log before the AOF buffer grows further."),
        );
    }
    if !aof_enabled && info.text("rdb_bgsave_in_progress") == "0" {
        let changes = info.num("rdb_changes_since_last_save").unwrap_or(0.0);
        let last_save_age = info
            .num("rdb_last_save_time")
            .map(|ts| chrono::Local::now().timestamp() as f64 - ts)
            .unwrap_or(0.0);
        if changes > 100_000.0 && last_save_age > 3600.0 {
            findings.push(
                Finding::new("Durability", Severity::Warn, "AOF off and RDB is stale", Investigate::Persistence)
                    .evidence(format!("{} changes since last save, {:.0} min ago", fmt_count(changes), last_save_age / 60.0))
                    .advise("A crash would lose everything written since the last snapshot. Enable AOF or tighten the save rules if that is not acceptable."),
            );
        }
    }

    // --- replication -----------------------------------------------------
    match info.role() {
        "master" if !state.replicas.is_empty() => {
            let worst = state.replicas.iter().max_by_key(|r| r.lag_secs).unwrap();
            findings.push(if worst.lag_secs >= t.replica_lag_secs {
                Finding::new("Replication", Severity::Warn, format!("replica lag {}s", worst.lag_secs), Investigate::Replication)
                    .evidence(format!("{}:{} state {} offset {}", worst.ip, worst.port, worst.state, worst.offset))
                    .advise("A lagging replica serves stale reads and slows failover. Check the replica host and the network link.")
            } else {
                Finding::new("Replication", Severity::Ok, format!("{} replica(s) in sync", state.replicas.len()), Investigate::Replication)
            });
        }
        "slave" => {
            let link = info.text("master_link_status");
            findings.push(if link == "up" {
                Finding::new("Replication", Severity::Ok, "master link up", Investigate::Replication)
                    .evidence(format!("master_last_io_seconds_ago {}", info.text("master_last_io_seconds_ago")))
            } else {
                Finding::new("Replication", Severity::Critical, format!("master link {link}"), Investigate::Replication)
                    .evidence(format!("master_sync_in_progress {}", info.text("master_sync_in_progress")))
                    .advise("This replica is not receiving updates from its master.")
            });
        }
        _ => {}
    }

    // --- CPU / network ---------------------------------------------------
    if let Some(cpu) = state.metrics.last("cpu") {
        findings.push(if cpu > 85.0 {
            Finding::new("Redis CPU", Severity::Warn, format!("{cpu:.0}% of one core"), Investigate::Slowlog)
                .evidence(format!("used_cpu_sys {} / used_cpu_user {}", info.text("used_cpu_sys"), info.text("used_cpu_user")))
                .advise("The command loop is close to saturating its core. Redis cannot spread command execution over more cores; reduce work per command or shard the keyspace.")
        } else {
            Finding::new("Redis CPU", Severity::Ok, format!("{cpu:.0}% of one core"), Investigate::Host)
        });
    }

    findings.sort_by_key(|f| std::cmp::Reverse(f.severity));
    findings
}

/// Ranked investigation areas, most severe first, for the "top areas" list.
pub fn top_areas(findings: &[Finding]) -> Vec<&Finding> {
    findings.iter().filter(|f| f.severity >= Severity::Warn).take(5).collect()
}
