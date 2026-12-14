//! Per-server worker thread: owns the Redis connection, polls metrics and runs
//! commands issued by the UI. The UI never blocks on Redis.

use super::model::*;
use super::parse;
use super::state::{Notice, ServerState};
use crate::config::{AuthMethod, ServerConfig};
use crate::metrics::{now_secs, RateTracker};
use redis::{Commands, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Requests sent from the UI to a server worker.
#[derive(Debug, Clone)]
pub enum Cmd {
    Connect,
    Disconnect,
    TestConnection,
    PollNow,
    SelectDb(i64),
    LoadConfig,
    LoadClients,
    LoadSlowlog { count: usize },
    SlowlogReset,
    LoadPubSub,
    LoadStreamInfo { key: String },
    /// Scan one page. `cursor` 0 starts a fresh listing.
    ScanKeys { pattern: String, cursor: u64, key_type: Option<KeyType> },
    InspectKey { key: String, page: usize },
    AnalyzeMemory { sample_limit: u64, depth: usize },
    AnalyzeTtl { sample_limit: u64, depth: usize },
    // --- write / destructive, gated by role and read_only in the caller ---
    DeleteKey { key: String },
    RenameKey { from: String, to: String },
    CopyKey { from: String, to: String },
    SetTtl { key: String, secs: i64 },
    PersistKey { key: String },
    SetStringValue { key: String, value: String },
    SetHashField { key: String, field: String, value: String },
    ExportKey { key: String, path: std::path::PathBuf },
    ConfigSet { name: String, value: String },
    FlushDb { db: i64 },
    BgSave,
    BgRewriteAof,
    Shutdown { save: bool },
    Quit,
}

pub struct WorkerCtx {
    pub cfg: ServerConfig,
    pub state: Arc<Mutex<ServerState>>,
    pub cancel: Arc<AtomicBool>,
}

/// Entry point of the worker thread.
pub fn run(mut ctx: WorkerCtx, rx: Receiver<Cmd>) {
    let mut conn: Option<redis::Connection> = None;
    let mut rates = RateBundle::default();
    let mut last_poll = Instant::now() - Duration::from_secs(60);
    let mut tick: u64 = 0;

    loop {
        let refresh = Duration::from_millis(ctx.cfg.refresh_ms.max(200));
        let wait = refresh.saturating_sub(last_poll.elapsed()).max(Duration::from_millis(25));

        match rx.recv_timeout(wait) {
            Ok(Cmd::Quit) => break,
            Ok(cmd) => {
                if handle(&mut ctx, &mut conn, cmd).is_break() {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }

        // Refresh config from the UI (interval, db, read-only policy may change).
        if let Ok(state) = ctx.state.lock() {
            ctx.cfg.refresh_ms = state.refresh_ms;
            ctx.cfg.read_only = state.read_only;
        }

        if conn.is_some() && last_poll.elapsed() >= refresh {
            last_poll = Instant::now();
            tick += 1;
            poll(&mut ctx, &mut conn, &mut rates, tick);
        }
    }

    if let Some(mut c) = conn.take() {
        let _: Result<(), _> = redis::cmd("QUIT").exec(&mut c);
    }
}

use std::ops::ControlFlow;

fn handle(
    ctx: &mut WorkerCtx,
    conn: &mut Option<redis::Connection>,
    cmd: Cmd,
) -> ControlFlow<()> {
    match cmd {
        Cmd::Quit => return ControlFlow::Break(()),
        Cmd::Connect => {
            set_conn_state(ctx, ConnState::Connecting);
            match connect(&ctx.cfg) {
                Ok(mut c) => {
                    // The handshake selected cfg.db. If the operator had moved to
                    // another database before reconnecting, restore that choice so
                    // the UI and the connection cannot disagree about which
                    // database the key views are reading.
                    let wanted = ctx.state.lock().map(|s| s.current_db).unwrap_or(ctx.cfg.db);
                    let mut active = ctx.cfg.db;
                    if wanted != ctx.cfg.db && wanted >= 0 {
                        match redis::cmd("SELECT").arg(wanted).exec(&mut c) {
                            Ok(()) => active = wanted,
                            Err(e) => notice_err(
                                ctx,
                                format!(
                                    "Reconnected on db{} - SELECT {wanted} failed: {}",
                                    ctx.cfg.db,
                                    redact(&e.to_string())
                                ),
                            ),
                        }
                    }
                    *conn = Some(c);
                    set_conn_state(ctx, ConnState::Connected);
                    with_state(ctx, |s| {
                        s.unsupported.clear();
                        s.connected_at = Some(chrono::Local::now());
                        s.current_db = active;
                        s.keys.clear();
                        s.key_detail = None;
                        s.notices.push(Notice::info(format!("Connected on db{active}")));
                    });
                }
                Err(e) => {
                    *conn = None;
                    set_conn_state(ctx, ConnState::Failed(redact(&e.to_string())));
                }
            }
        }
        Cmd::TestConnection => match connect(&ctx.cfg) {
            Ok(mut c) => {
                let pong: redis::RedisResult<String> = redis::cmd("PING").query(&mut c);
                let msg = match pong {
                    Ok(reply) => format!("PING -> {reply}"),
                    Err(e) => format!("PING failed: {}", redact(&e.to_string())),
                };
                with_state(ctx, |s| s.notices.push(Notice::info(msg.clone())));
            }
            Err(e) => {
                let msg = format!("Connection failed: {}", redact(&e.to_string()));
                with_state(ctx, |s| s.notices.push(Notice::error(msg.clone())));
            }
        },
        Cmd::Disconnect => {
            if let Some(mut c) = conn.take() {
                let _: Result<(), _> = redis::cmd("QUIT").exec(&mut c);
            }
            set_conn_state(ctx, ConnState::Disconnected);
        }
        Cmd::SelectDb(db) => {
            if let Some(c) = conn.as_mut() {
                let result: redis::RedisResult<()> = redis::cmd("SELECT").arg(db).exec(c);
                report(ctx, result.map(|_| format!("Selected DB {db}")));
                with_state(ctx, |s| {
                    s.current_db = db;
                    s.keys.clear();
                    s.key_detail = None;
                });
            }
        }
        Cmd::PollNow => {}
        other => {
            let Some(c) = conn.as_mut() else {
                with_state(ctx, |s| s.notices.push(Notice::error("Not connected")));
                return ControlFlow::Continue(());
            };
            run_command(ctx, c, other);
        }
    }
    ControlFlow::Continue(())
}

fn run_command(ctx: &WorkerCtx, c: &mut redis::Connection, cmd: Cmd) {
    match cmd {
        Cmd::LoadConfig => {
            let result: redis::RedisResult<Vec<String>> =
                redis::cmd("CONFIG").arg("GET").arg("*").query(c);
            match result {
                Ok(flat) => {
                    let mut entries: Vec<ConfigEntry> = flat
                        .chunks(2)
                        .filter(|pair| pair.len() == 2)
                        .map(|pair| ConfigEntry {
                            name: pair[0].clone(),
                            value: pair[1].clone(),
                            group: ConfigGroup::classify(&pair[0]),
                        })
                        .collect();
                    entries.sort_by(|a, b| a.name.cmp(&b.name));
                    with_state(ctx, |s| {
                        s.config = entries.clone();
                        s.config_loaded_at = Some(chrono::Local::now());
                    });
                }
                Err(e) => report_aux_failure(ctx, "CONFIG GET", &e),
            }
        }
        Cmd::LoadClients => {
            let result: redis::RedisResult<String> = redis::cmd("CLIENT").arg("LIST").query(c);
            match result {
                Ok(raw) => {
                    let clients = parse::parse_client_list(&raw);
                    with_state(ctx, |s| s.clients = clients.clone());
                }
                Err(e) => report_aux_failure(ctx, "CLIENT LIST", &e),
            }
        }
        Cmd::LoadSlowlog { count } => {
            let result: redis::RedisResult<Value> =
                redis::cmd("SLOWLOG").arg("GET").arg(count).query(c);
            match result {
                Ok(value) => {
                    let entries = parse_slowlog(&value);
                    with_state(ctx, |s| s.slowlog = entries.clone());
                }
                Err(e) => report_aux_failure(ctx, "SLOWLOG GET", &e),
            }
        }
        Cmd::SlowlogReset => {
            let result: redis::RedisResult<()> = redis::cmd("SLOWLOG").arg("RESET").exec(c);
            report(ctx, result.map(|_| "Slowlog reset".to_string()));
            with_state(ctx, |s| s.slowlog.clear());
        }
        Cmd::LoadPubSub => {
            let channels: redis::RedisResult<Vec<String>> =
                redis::cmd("PUBSUB").arg("CHANNELS").query(c);
            match channels {
                Ok(names) => {
                    let mut list = Vec::new();
                    for chunk in names.chunks(64) {
                        let mut command = redis::cmd("PUBSUB");
                        command.arg("NUMSUB");
                        for name in chunk {
                            command.arg(name);
                        }
                        let counts: redis::RedisResult<Vec<Value>> = command.query(c);
                        if let Ok(values) = counts {
                            for pair in values.chunks(2) {
                                if pair.len() == 2 {
                                    list.push(PubSubChannel {
                                        name: value_string(&pair[0]),
                                        subscribers: value_i64(&pair[1]).unwrap_or(0),
                                    });
                                }
                            }
                        }
                    }
                    let patterns: i64 = redis::cmd("PUBSUB").arg("NUMPAT").query(c).unwrap_or(0);
                    list.sort_by_key(|a| std::cmp::Reverse(a.subscribers));
                    with_state(ctx, |s| {
                        s.pubsub = list.clone();
                        s.pubsub_patterns = patterns;
                    });
                }
                Err(e) => report_aux_failure(ctx, "PUBSUB", &e),
            }
        }
        Cmd::LoadStreamInfo { key } => match stream_info(c, &key) {
            Ok(info) => with_state(ctx, |s| s.stream = Some(info.clone())),
            Err(e) => report_aux_failure(ctx, "XINFO", &e),
        },
        Cmd::ScanKeys { pattern, cursor, key_type } => {
            scan_page(ctx, c, &pattern, cursor, key_type);
        }
        Cmd::InspectKey { key, page } => match inspect_key(ctx, c, &key, page) {
            Ok(detail) => with_state(ctx, |s| s.key_detail = Some(detail.clone())),
            Err(e) => notice_err(ctx, format!("Inspect failed: {e}")),
        },
        Cmd::AnalyzeMemory { sample_limit, depth } => analyze_memory(ctx, c, sample_limit, depth),
        Cmd::AnalyzeTtl { sample_limit, depth } => analyze_ttl(ctx, c, sample_limit, depth),

        Cmd::DeleteKey { key } => {
            let before = key_summary(c, &key);
            let result: redis::RedisResult<i64> = redis::cmd("DEL").arg(&key).query(c);
            audit(ctx, "DELETE KEY", &key, Some(before), None, result.as_ref().map(|_| ()));
            report(ctx, result.map(|n| format!("Deleted {n} key(s): {key}")));
            with_state(ctx, |s| {
                s.keys.rows.retain(|row| row.key != key);
                if s.key_detail.as_ref().is_some_and(|d| d.key == key) {
                    s.key_detail = None;
                }
            });
        }
        Cmd::RenameKey { from, to } => {
            let result: redis::RedisResult<()> = redis::cmd("RENAME").arg(&from).arg(&to).exec(c);
            audit(ctx, "RENAME KEY", &from, Some(from.clone()), Some(to.clone()), result.as_ref().map(|_| ()));
            report(ctx, result.map(|_| format!("Renamed {from} -> {to}")));
        }
        Cmd::CopyKey { from, to } => {
            let result: redis::RedisResult<i64> = redis::cmd("COPY").arg(&from).arg(&to).query(c);
            audit(ctx, "DUPLICATE KEY", &from, None, Some(to.clone()), result.as_ref().map(|_| ()));
            report(
                ctx,
                result.map(|n| {
                    if n == 1 {
                        format!("Copied {from} -> {to}")
                    } else {
                        format!("Copy refused: {to} already exists")
                    }
                }),
            );
        }
        Cmd::SetTtl { key, secs } => {
            let before = ttl_of(c, &key);
            let result: redis::RedisResult<i64> = redis::cmd("EXPIRE").arg(&key).arg(secs).query(c);
            audit(
                ctx,
                "SET TTL",
                &key,
                Some(format!("ttl={before}")),
                Some(format!("ttl={secs}")),
                result.as_ref().map(|_| ()),
            );
            report(ctx, result.map(|n| {
                if n == 1 { format!("TTL of {key} set to {secs}s") } else { format!("{key} not found") }
            }));
        }
        Cmd::PersistKey { key } => {
            let before = ttl_of(c, &key);
            let result: redis::RedisResult<i64> = redis::cmd("PERSIST").arg(&key).query(c);
            audit(
                ctx,
                "REMOVE TTL",
                &key,
                Some(format!("ttl={before}")),
                Some("ttl=none".into()),
                result.as_ref().map(|_| ()),
            );
            report(ctx, result.map(|_| format!("TTL removed from {key}")));
        }
        Cmd::SetStringValue { key, value } => {
            let before = read_string_preview(c, &key);
            let result: redis::RedisResult<()> = redis::cmd("SET").arg(&key).arg(&value).exec(c);
            audit(ctx, "MODIFY KEY", &key, before, Some(truncate(&value, 256)), result.as_ref().map(|_| ()));
            report(ctx, result.map(|_| format!("Updated {key}")));
        }
        Cmd::SetHashField { key, field, value } => {
            let before: Option<String> = c.hget(&key, &field).ok();
            let result: redis::RedisResult<i64> =
                redis::cmd("HSET").arg(&key).arg(&field).arg(&value).query(c);
            audit(
                ctx,
                "MODIFY KEY",
                &format!("{key}[{field}]"),
                before.map(|v| truncate(&v, 256)),
                Some(truncate(&value, 256)),
                result.as_ref().map(|_| ()),
            );
            report(ctx, result.map(|_| format!("Updated {key}[{field}]")));
        }
        Cmd::ExportKey { key, path } => {
            let result = export_key(c, &key, &path);
            audit(ctx, "EXPORT KEY", &key, None, Some(path.display().to_string()), result.as_ref().map(|_| ()));
            report(ctx, result.map(|_| format!("Exported {key} to {}", path.display())));
        }
        Cmd::ConfigSet { name, value } => {
            let before: Vec<String> =
                redis::cmd("CONFIG").arg("GET").arg(&name).query(c).unwrap_or_default();
            let old = before.get(1).cloned().unwrap_or_default();
            let result: redis::RedisResult<()> =
                redis::cmd("CONFIG").arg("SET").arg(&name).arg(&value).exec(c);
            let redacted_old = if name.contains("pass") || name.contains("auth") { "<redacted>".into() } else { old };
            let redacted_new = if name.contains("pass") || name.contains("auth") { "<redacted>".into() } else { value.clone() };
            audit(
                ctx,
                "CONFIG CHANGED",
                &name,
                Some(redacted_old),
                Some(redacted_new),
                result.as_ref().map(|_| ()),
            );
            report(ctx, result.map(|_| format!("CONFIG SET {name}")));
            run_command(ctx, c, Cmd::LoadConfig);
        }
        Cmd::FlushDb { db } => {
            let result: redis::RedisResult<()> = redis::cmd("FLUSHDB").arg("ASYNC").exec(c);
            audit(ctx, "FLUSH DATABASE", &format!("db{db}"), None, None, result.as_ref().map(|_| ()));
            report(ctx, result.map(|_| format!("Flushed db{db}")));
            with_state(ctx, |s| {
                s.keys.clear();
                s.key_detail = None;
            });
        }
        Cmd::BgSave => {
            let result: redis::RedisResult<String> = redis::cmd("BGSAVE").query(c);
            audit(ctx, "BACKUP CREATED", "RDB", None, None, result.as_ref().map(|_| ()));
            report(ctx, result.map(|reply| format!("BGSAVE: {reply}")));
        }
        Cmd::BgRewriteAof => {
            let result: redis::RedisResult<String> = redis::cmd("BGREWRITEAOF").query(c);
            audit(ctx, "AOF REWRITE", "AOF", None, None, result.as_ref().map(|_| ()));
            report(ctx, result.map(|reply| format!("BGREWRITEAOF: {reply}")));
        }
        Cmd::Shutdown { save } => {
            let mut command = redis::cmd("SHUTDOWN");
            command.arg(if save { "SAVE" } else { "NOSAVE" });
            // A successful SHUTDOWN closes the socket, which surfaces as an IO
            // error. Treat a broken pipe here as the expected outcome.
            let result: redis::RedisResult<()> = command.exec(c);
            let ok = match &result {
                Ok(_) => true,
                Err(e) => e.is_io_error() || e.is_connection_dropped(),
            };
            audit(
                ctx,
                "REDIS SHUTDOWN",
                &ctx.cfg.endpoint(),
                None,
                Some(if save { "SAVE".into() } else { "NOSAVE".to_string() }),
                if ok { Ok(()) } else { result.as_ref().map(|_| ()) },
            );
            if ok {
                notice_info(ctx, "SHUTDOWN sent; connection closed");
                set_conn_state(ctx, ConnState::Disconnected);
            } else if let Err(e) = result {
                notice_err(ctx, format!("SHUTDOWN failed: {e}"));
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- connection

fn connect(cfg: &ServerConfig) -> redis::RedisResult<redis::Connection> {
    let addr = if cfg.tls {
        ConnectionAddr::TcpTls {
            host: cfg.host.clone(),
            port: cfg.port,
            insecure: cfg.tls_insecure,
            tls_params: None,
        }
    } else {
        ConnectionAddr::Tcp(cfg.host.clone(), cfg.port)
    };

    let mut redis_settings = RedisConnectionInfo::default().set_db(cfg.db);
    if cfg.auth == AuthMethod::UserPassword && !cfg.username.is_empty() {
        redis_settings = redis_settings.set_username(&cfg.username);
    }
    if cfg.auth != AuthMethod::None
        && let Some(password) = cfg.load_password() {
            redis_settings = redis_settings.set_password(&password);
        }

    // ConnectionInfo has no public constructor, so start from a parsed URL that
    // carries no credentials and replace the address and handshake settings.
    let info = "redis://127.0.0.1/"
        .into_connection_info()?
        .set_addr(addr)
        .set_redis_settings(redis_settings);

    let client = redis::Client::open(info)?;
    let timeout = Duration::from_millis(cfg.connect_timeout_ms.max(500));
    let conn = client.get_connection_with_timeout(timeout)?;
    conn.set_read_timeout(Some(Duration::from_secs(15)))?;
    conn.set_write_timeout(Some(timeout))?;
    Ok(conn)
}

/// True when the server rejected the command itself rather than its arguments:
/// the command was removed with `rename-command`, is blocked by the managed
/// service, or the authenticated user has no permission for it.
fn is_command_refused(e: &redis::RedisError) -> bool {
    let message = e.to_string().to_ascii_lowercase();
    message.contains("unknown command")
        || message.contains("noperm")
        || message.contains("not allowed")
        || message.contains("is disabled")
        || message.contains("unsupported command")
}

/// Records a refused command so the poll loop skips it and the views can explain
/// the gap. Returns true when this was the first refusal.
fn mark_unsupported(ctx: &WorkerCtx, command: &str, e: &redis::RedisError) -> bool {
    let reason = redact(&e.to_string());
    let mut first = false;
    with_state(ctx, |s| {
        first = s.unsupported.insert(command.to_string(), reason.clone()).is_none();
    });
    first
}

/// Reports a failed auxiliary command once, then stays quiet about it.
fn report_aux_failure(ctx: &WorkerCtx, command: &str, e: &redis::RedisError) {
    if is_command_refused(e) {
        if mark_unsupported(ctx, command, e) {
            notice_err(
                ctx,
                format!("{command} is not available on this server: {}", redact(&e.to_string())),
            );
        }
        return;
    }
    notice_err(ctx, format!("{command} failed: {}", redact(&e.to_string())));
}

/// Strips anything that could carry a credential out of an error string before
/// it reaches the UI or the log.
fn redact(message: &str) -> String {
    let mut out = message.to_string();
    for needle in ["AUTH", "auth", "password", "PASSWORD"] {
        if let Some(pos) = out.find(needle) {
            out.truncate(pos);
            out.push_str("<redacted>");
            break;
        }
    }
    out
}

// --------------------------------------------------------------------- poll

#[derive(Default)]
struct RateBundle {
    commands: RateTracker,
    net_in: RateTracker,
    net_out: RateTracker,
    expired: RateTracker,
    evicted: RateTracker,
    cpu_sys: RateTracker,
    cpu_user: RateTracker,
    per_command: HashMap<String, RateTracker>,
}

fn poll(
    ctx: &mut WorkerCtx,
    conn: &mut Option<redis::Connection>,
    rates: &mut RateBundle,
    tick: u64,
) {
    let Some(c) = conn.as_mut() else { return };
    let raw: redis::RedisResult<String> = redis::cmd("INFO").arg("all").query(c);
    let raw = match raw {
        Ok(raw) => raw,
        Err(e) => {
            let message = redact(&e.to_string());
            if e.is_io_error() || e.is_connection_dropped() {
                *conn = None;
                set_conn_state(ctx, ConnState::Failed(message));
            } else {
                notice_err(ctx, format!("INFO failed: {message}"));
            }
            return;
        }
    };

    let mut info = parse::parse_info(&raw);
    let t = now_secs();

    // Per-command rates from the cumulative call counters.
    let mut total_rate = 0.0;
    for stat in &mut info.commandstats {
        let tracker = rates.per_command.entry(stat.command.clone()).or_default();
        stat.rate = tracker.update(stat.calls as f64, t).unwrap_or(0.0);
        total_rate += stat.rate;
    }
    for stat in &mut info.commandstats {
        stat.share = if total_rate > 0.0 { stat.rate / total_rate } else { 0.0 };
    }
    info.commandstats.sort_by(|a, b| b.rate.total_cmp(&a.rate).then(b.calls.cmp(&a.calls)));

    let ops = info
        .num("total_commands_processed")
        .and_then(|v| rates.commands.update(v, t))
        .or_else(|| info.num("instantaneous_ops_per_sec"));
    let net_in = info.num("total_net_input_bytes").and_then(|v| rates.net_in.update(v, t));
    let net_out = info.num("total_net_output_bytes").and_then(|v| rates.net_out.update(v, t));
    let expired_rate = info.num("expired_keys").and_then(|v| rates.expired.update(v, t));
    let evicted_rate = info.num("evicted_keys").and_then(|v| rates.evicted.update(v, t));
    // used_cpu_* are cumulative CPU seconds, so their rate is a core count.
    let cpu = match (
        info.num("used_cpu_sys").and_then(|v| rates.cpu_sys.update(v, t)),
        info.num("used_cpu_user").and_then(|v| rates.cpu_user.update(v, t)),
    ) {
        (Some(sys), Some(user)) => Some((sys + user) * 100.0),
        _ => None,
    };

    let replicas = parse::parse_replicas(&info);

    with_state(ctx, |s| {
        let m = &mut s.metrics;
        if let Some(ops) = ops {
            m.push("ops", t, ops);
        }
        if let Some(v) = info.num("used_memory") {
            m.push("memory_used", t, v);
        }
        if let Some(v) = info.num("used_memory_rss") {
            m.push("memory_rss", t, v);
        }
        if let Some(v) = info.num("mem_fragmentation_ratio") {
            m.push("fragmentation", t, v);
        }
        if let Some(v) = info.num("connected_clients") {
            m.push("clients", t, v);
        }
        if let Some(v) = info.num("blocked_clients") {
            m.push("blocked_clients", t, v);
        }
        if let Some(v) = info.hit_rate() {
            m.push("hit_rate", t, v * 100.0);
        }
        if let Some(v) = net_in {
            m.push("net_in", t, v);
        }
        if let Some(v) = net_out {
            m.push("net_out", t, v);
        }
        if let Some(v) = cpu {
            m.push("cpu", t, v);
        }
        if let Some(v) = expired_rate {
            m.push("expired_rate", t, v);
        }
        if let Some(v) = evicted_rate {
            m.push("evicted_rate", t, v);
        }
        if let Some(v) = info.num("evicted_keys") {
            m.push("evicted_total", t, v);
        }
        m.push("keys", t, info.total_keys() as f64);
        if let Some(lag) = replicas.iter().map(|r| r.lag_secs).max() {
            m.push("replica_lag", t, lag as f64);
        }
        if let Some(v) = info.num("master_repl_offset") {
            m.push("repl_offset", t, v);
        }
        if let Some(v) = info.num("master_last_io_seconds_ago") {
            m.push("master_link_age", t, v);
        }
        // Mean latency over all commands this tick, in milliseconds.
        if !info.latencystats.is_empty() {
            let sum: f64 = info.latencystats.values().sum();
            m.push("latency_p50", t, sum / info.latencystats.len() as f64 / 1000.0);
        }

        s.info = info.clone();
        s.replicas = replicas.clone();
        s.last_poll = Some(chrono::Local::now());
        s.conn = ConnState::Connected;
    });

    // Cheaper cadence for the heavier auxiliary commands, skipping any the
    // server has already refused.
    let every = |n: u64| tick.is_multiple_of(n);
    let available = |command: &str| {
        ctx.state.lock().map(|s| !s.is_unsupported(command)).unwrap_or(true)
    };
    if every(3) && available("CLIENT LIST") {
        run_command(ctx, c, Cmd::LoadClients);
    }
    if every(5) && available("SLOWLOG GET") {
        let count = ctx.state.lock().map(|s| s.slowlog_fetch).unwrap_or(128);
        run_command(ctx, c, Cmd::LoadSlowlog { count });
    }
    if every(10) && available("PUBSUB") {
        run_command(ctx, c, Cmd::LoadPubSub);
    }
    // CONFIG GET * is read once on connect, and again on the configured
    // interval when auto-refresh is on.
    let config_ticks = ctx.state.lock().map(|s| s.config_refresh_ticks()).unwrap_or(0);
    if available("CONFIG GET") && (tick == 1 || (config_ticks > 0 && every(config_ticks))) {
        run_command(ctx, c, Cmd::LoadConfig);
    }
}

// ------------------------------------------------------------------- keys

fn scan_page(
    ctx: &WorkerCtx,
    c: &mut redis::Connection,
    pattern: &str,
    cursor: u64,
    key_type: Option<KeyType>,
) {
    let (count, page_size) = ctx
        .state
        .lock()
        .map(|s| (s.scan_count, s.page_size))
        .unwrap_or((500, 200));

    with_state(ctx, |s| {
        s.keys.scanning = true;
        if cursor == 0 {
            s.keys.rows.clear();
        }
    });

    let mut current = cursor;
    let mut collected: Vec<String> = Vec::new();
    let started = Instant::now();

    // SCAN returns "up to COUNT" per call, so loop until the page is filled,
    // the keyspace ends, or the caller cancels.
    loop {
        let mut command = redis::cmd("SCAN");
        command.arg(current).arg("MATCH").arg(pattern).arg("COUNT").arg(count);
        if let Some(arg) = key_type.and_then(KeyType::scan_arg) {
            command.arg("TYPE").arg(arg);
        }
        let result: redis::RedisResult<(u64, Vec<String>)> = command.query(c);
        match result {
            Ok((next, batch)) => {
                collected.extend(batch);
                current = next;
                let done = current == 0;
                if done || collected.len() >= page_size || ctx.cancel.load(Ordering::Relaxed) {
                    let rows = enrich(c, &collected);
                    with_state(ctx, |s| {
                        s.keys.rows.extend(rows.clone());
                        s.keys.cursor = current;
                        s.keys.done = done;
                        s.keys.scanning = false;
                        s.keys.last_scan_ms = started.elapsed().as_millis() as u64;
                    });
                    ctx.cancel.store(false, Ordering::Relaxed);
                    return;
                }
            }
            Err(e) => {
                let message = format!("SCAN failed: {e}");
                with_state(ctx, |s| {
                    s.keys.scanning = false;
                    s.notices.push(Notice::error(message.clone()));
                });
                return;
            }
        }
    }
}

/// Fills in type, TTL and memory for a batch of keys using pipelines.
fn enrich(c: &mut redis::Connection, keys: &[String]) -> Vec<KeyRow> {
    if keys.is_empty() {
        return Vec::new();
    }
    let mut types = redis::pipe();
    let mut ttls = redis::pipe();
    for key in keys {
        types.cmd("TYPE").arg(key);
        ttls.cmd("TTL").arg(key);
    }
    let type_values: Vec<String> = types.query(c).unwrap_or_else(|_| vec!["none".into(); keys.len()]);
    let ttl_values: Vec<i64> = ttls.query(c).unwrap_or_else(|_| vec![-1; keys.len()]);

    // MEMORY USAGE is unavailable on some managed Redis services; degrade to -1.
    let mut memory_pipe = redis::pipe();
    for key in keys {
        memory_pipe.cmd("MEMORY").arg("USAGE").arg(key).arg("SAMPLES").arg(0);
    }
    let memory_values: Vec<i64> = memory_pipe
        .query::<Vec<Option<i64>>>(c)
        .map(|values| values.into_iter().map(|v| v.unwrap_or(-1)).collect())
        .unwrap_or_else(|_| vec![-1; keys.len()]);

    keys.iter()
        .enumerate()
        .map(|(i, key)| KeyRow {
            key: key.clone(),
            key_type: KeyType::parse(type_values.get(i).map(String::as_str).unwrap_or("none")),
            ttl_secs: ttl_values.get(i).copied().unwrap_or(-1),
            memory_bytes: memory_values.get(i).copied().unwrap_or(-1),
        })
        .collect()
}

/// Elements fetched per page for collection types.
const PAGE_ELEMENTS: usize = 200;
/// Bytes of a string value fetched per page.
const STRING_CHUNK: usize = 8 * 1024;

fn inspect_key(
    ctx: &WorkerCtx,
    c: &mut redis::Connection,
    key: &str,
    page: usize,
) -> redis::RedisResult<KeyDetail> {
    let type_raw: String = redis::cmd("TYPE").arg(key).query(c)?;
    let key_type = KeyType::parse(&type_raw);
    let ttl: i64 = redis::cmd("TTL").arg(key).query(c).unwrap_or(-1);
    let encoding: String =
        redis::cmd("OBJECT").arg("ENCODING").arg(key).query(c).unwrap_or_else(|_| "-".into());
    let memory: i64 = redis::cmd("MEMORY")
        .arg("USAGE")
        .arg(key)
        .arg("SAMPLES")
        .arg(0)
        .query(c)
        .unwrap_or(-1);
    let db = ctx.state.lock().map(|s| s.current_db).unwrap_or(0);

    let start = (page * PAGE_ELEMENTS) as i64;
    let (size, value, truncated) = match key_type {
        KeyType::String => {
            let total: usize = redis::cmd("STRLEN").arg(key).query(c).unwrap_or(0);
            let offset = page * STRING_CHUNK;
            let end = (offset + STRING_CHUNK).min(total.max(1)) as i64 - 1;
            let bytes: Vec<u8> = redis::cmd("GETRANGE")
                .arg(key)
                .arg(offset as i64)
                .arg(end.max(offset as i64))
                .query(c)
                .unwrap_or_default();
            let binary = bytes.iter().any(|b| *b == 0 || (*b < 0x09));
            let chunk = String::from_utf8_lossy(&bytes).to_string();
            (
                total as i64,
                KeyValue::StringChunk { chunk, offset, total_len: total, binary },
                total > offset + STRING_CHUNK,
            )
        }
        KeyType::Hash => {
            let size: i64 = redis::cmd("HLEN").arg(key).query(c).unwrap_or(0);
            let cursor = page as u64;
            let (next, flat): (u64, Vec<String>) = redis::cmd("HSCAN")
                .arg(key)
                .arg(cursor)
                .arg("COUNT")
                .arg(PAGE_ELEMENTS)
                .query(c)?;
            let items: Vec<(String, String)> = flat
                .chunks(2)
                .filter(|pair| pair.len() == 2)
                .map(|pair| (pair[0].clone(), truncate(&pair[1], 4096)))
                .collect();
            let more = next != 0;
            (size, KeyValue::Pairs { items, cursor: next }, more)
        }
        KeyType::List => {
            let size: i64 = redis::cmd("LLEN").arg(key).query(c).unwrap_or(0);
            let stop = start + PAGE_ELEMENTS as i64 - 1;
            let items: Vec<String> = redis::cmd("LRANGE").arg(key).arg(start).arg(stop).query(c)?;
            let more = size > stop + 1;
            (size, KeyValue::Items { items, start }, more)
        }
        KeyType::Set => {
            let size: i64 = redis::cmd("SCARD").arg(key).query(c).unwrap_or(0);
            // `page` carries the SSCAN cursor for sets: cursors are opaque
            // values returned by the server, not sequential page numbers.
            let (next, items): (u64, Vec<String>) = redis::cmd("SSCAN")
                .arg(key)
                .arg(page as u64)
                .arg("COUNT")
                .arg(PAGE_ELEMENTS)
                .query(c)?;
            (size, KeyValue::ScanItems { items, cursor: next }, next != 0)
        }
        KeyType::ZSet => {
            let size: i64 = redis::cmd("ZCARD").arg(key).query(c).unwrap_or(0);
            let stop = start + PAGE_ELEMENTS as i64 - 1;
            let flat: Vec<String> = redis::cmd("ZRANGE")
                .arg(key)
                .arg(start)
                .arg(stop)
                .arg("WITHSCORES")
                .query(c)?;
            let items: Vec<(String, f64)> = flat
                .chunks(2)
                .filter(|pair| pair.len() == 2)
                .map(|pair| (pair[0].clone(), pair[1].parse().unwrap_or(f64::NAN)))
                .collect();
            (size, KeyValue::Scored { items, start }, size > stop + 1)
        }
        KeyType::Stream => {
            let size: i64 = redis::cmd("XLEN").arg(key).query(c).unwrap_or(0);
            let raw: Value = redis::cmd("XRANGE")
                .arg(key)
                .arg("-")
                .arg("+")
                .arg("COUNT")
                .arg(PAGE_ELEMENTS)
                .query(c)?;
            (size, KeyValue::StreamEntries { items: parse_stream_entries(&raw) }, size > PAGE_ELEMENTS as i64)
        }
        KeyType::Json => {
            let json: Option<String> =
                redis::cmd("JSON.GET").arg(key).arg("$").query(c).unwrap_or(None);
            let text = json.unwrap_or_else(|| "<RedisJSON module not available>".into());
            let len = text.len();
            (
                len as i64,
                KeyValue::StringChunk { chunk: truncate(&text, STRING_CHUNK), offset: 0, total_len: len, binary: false },
                len > STRING_CHUNK,
            )
        }
        KeyType::None => (0, KeyValue::Unsupported("Key does not exist".into()), false),
        KeyType::Other => (
            0,
            KeyValue::Unsupported(format!("Type '{type_raw}' has no viewer; encoding {encoding}")),
            false,
        ),
    };

    Ok(KeyDetail {
        key: key.to_string(),
        db,
        key_type,
        encoding,
        memory_bytes: memory,
        ttl_secs: ttl,
        size,
        value,
        truncated,
    })
}

fn export_key(
    c: &mut redis::Connection,
    key: &str,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    let type_raw: String = redis::cmd("TYPE").arg(key).query(c)?;
    let ttl: i64 = redis::cmd("TTL").arg(key).query(c).unwrap_or(-1);
    let value = match KeyType::parse(&type_raw) {
        KeyType::String => {
            let raw: Vec<u8> = redis::cmd("GET").arg(key).query(c)?;
            serde_json::Value::String(String::from_utf8_lossy(&raw).to_string())
        }
        KeyType::Hash => {
            let map: std::collections::HashMap<String, String> =
                redis::cmd("HGETALL").arg(key).query(c)?;
            serde_json::to_value(map)?
        }
        KeyType::List => {
            let items: Vec<String> = redis::cmd("LRANGE").arg(key).arg(0).arg(-1).query(c)?;
            serde_json::to_value(items)?
        }
        KeyType::Set => {
            let items: Vec<String> = redis::cmd("SMEMBERS").arg(key).query(c)?;
            serde_json::to_value(items)?
        }
        KeyType::ZSet => {
            let flat: Vec<String> =
                redis::cmd("ZRANGE").arg(key).arg(0).arg(-1).arg("WITHSCORES").query(c)?;
            serde_json::to_value(flat)?
        }
        KeyType::Stream => {
            let raw: Value = redis::cmd("XRANGE").arg(key).arg("-").arg("+").query(c)?;
            serde_json::to_value(
                parse_stream_entries(&raw)
                    .into_iter()
                    .map(|(id, fields)| (id, fields.into_iter().collect::<Vec<_>>()))
                    .collect::<Vec<_>>(),
            )?
        }
        other => serde_json::Value::String(format!("<no exporter for {}>", other.label())),
    };
    let document = serde_json::json!({
        "key": key,
        "type": type_raw,
        "ttl": ttl,
        "exported_at": chrono::Local::now().to_rfc3339(),
        "value": value,
    });
    std::fs::write(path, serde_json::to_string_pretty(&document)?)?;
    Ok(())
}

// --------------------------------------------------------------- analysis

/// Sampled memory scan. Runs in batches so it can be cancelled and so it never
/// holds the connection in one long blocking call.
fn analyze_memory(ctx: &WorkerCtx, c: &mut redis::Connection, sample_limit: u64, depth: usize) {
    let (db, scan_count, delay) = ctx
        .state
        .lock()
        .map(|s| (s.current_db, s.scan_count, s.scan_delay_ms))
        .unwrap_or((0, 500, 5));
    let total_keys = ctx
        .state
        .lock()
        .ok()
        .and_then(|s| s.info.keyspace.iter().find(|k| k.index == db).map(|k| k.keys))
        .unwrap_or(0);

    let mut analysis = MemoryAnalysis { db, total_keys_in_db: total_keys, ..Default::default() };
    let mut buckets: HashMap<String, PrefixUsage> = HashMap::new();
    let mut largest: Vec<KeyRow> = Vec::new();
    let mut cursor = 0u64;
    ctx.cancel.store(false, Ordering::Relaxed);
    with_state(ctx, |s| s.busy = Some("Memory analysis".into()));

    loop {
        let result: redis::RedisResult<(u64, Vec<String>)> = redis::cmd("SCAN")
            .arg(cursor)
            .arg("COUNT")
            .arg(scan_count)
            .query(c);
        let (next, batch) = match result {
            Ok(v) => v,
            Err(e) => {
                notice_err(ctx, format!("Memory analysis SCAN failed: {e}"));
                break;
            }
        };
        cursor = next;

        let rows = enrich(c, &batch);
        for row in rows {
            let bytes = row.memory_bytes.max(0) as u64;
            analysis.sampled_keys += 1;
            analysis.sampled_bytes += bytes;
            let bucket = buckets.entry(parse::prefix_of(&row.key, depth)).or_default();
            if bucket.prefix.is_empty() {
                bucket.prefix = parse::prefix_of(&row.key, depth);
            }
            bucket.keys += 1;
            bucket.bytes += bytes;
            largest.push(row);
        }
        // Keep the top list bounded while scanning.
        if largest.len() > 512 {
            largest.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
            largest.truncate(100);
        }

        with_state(ctx, |s| s.progress = Some((analysis.sampled_keys, sample_limit)));

        let done = cursor == 0;
        let hit_limit = sample_limit > 0 && analysis.sampled_keys >= sample_limit;
        if done || hit_limit || ctx.cancel.load(Ordering::Relaxed) {
            analysis.complete = done;
            break;
        }
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
    }

    largest.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
    largest.truncate(100);
    analysis.largest = largest;
    analysis.prefixes = {
        let mut list: Vec<PrefixUsage> = buckets.into_values().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.bytes));
        list.truncate(200);
        list
    };
    analysis.avg_key_bytes = if analysis.sampled_keys > 0 {
        analysis.sampled_bytes as f64 / analysis.sampled_keys as f64
    } else {
        0.0
    };
    analysis.finished_at = Some(chrono::Local::now());

    with_state(ctx, |s| {
        s.memory = Some(analysis.clone());
        s.busy = None;
        s.progress = None;
    });
    ctx.cancel.store(false, Ordering::Relaxed);
}

/// Sampled TTL scan (spec section 7).
fn analyze_ttl(ctx: &WorkerCtx, c: &mut redis::Connection, sample_limit: u64, depth: usize) {
    let (db, scan_count, delay) = ctx
        .state
        .lock()
        .map(|s| (s.current_db, s.scan_count, s.scan_delay_ms))
        .unwrap_or((0, 500, 5));
    let total_keys = ctx
        .state
        .lock()
        .ok()
        .and_then(|s| s.info.keyspace.iter().find(|k| k.index == db).map(|k| k.keys))
        .unwrap_or(0);

    let mut analysis = TtlAnalysis { db, total_keys_in_db: total_keys, ..Default::default() };
    let mut ttl_sum = 0f64;
    let mut ttl_count = 0u64;
    let mut buckets: HashMap<String, (u64, u64)> = HashMap::new();
    let mut cursor = 0u64;
    ctx.cancel.store(false, Ordering::Relaxed);
    with_state(ctx, |s| s.busy = Some("TTL analysis".into()));

    loop {
        let result: redis::RedisResult<(u64, Vec<String>)> =
            redis::cmd("SCAN").arg(cursor).arg("COUNT").arg(scan_count).query(c);
        let (next, batch) = match result {
            Ok(v) => v,
            Err(e) => {
                notice_err(ctx, format!("TTL analysis SCAN failed: {e}"));
                break;
            }
        };
        cursor = next;

        let mut pipe = redis::pipe();
        for key in &batch {
            pipe.cmd("TTL").arg(key);
        }
        let ttls: Vec<i64> = pipe.query(c).unwrap_or_else(|_| vec![-1; batch.len()]);

        for (key, ttl) in batch.iter().zip(ttls) {
            analysis.sampled_keys += 1;
            let bucket = buckets.entry(parse::prefix_of(key, depth)).or_default();
            bucket.0 += 1;
            match ttl {
                -1 => {
                    analysis.no_expiry += 1;
                    bucket.1 += 1;
                }
                // -2 means the key expired between SCAN and TTL.
                -2 => {}
                secs => {
                    ttl_sum += secs as f64;
                    ttl_count += 1;
                    if secs < 60 {
                        analysis.expiring_under_1m += 1;
                    } else if secs < 300 {
                        analysis.expiring_under_5m += 1;
                    } else if secs < 3600 {
                        analysis.expiring_under_1h += 1;
                    } else {
                        analysis.expiring_over_1h += 1;
                    }
                }
            }
        }

        with_state(ctx, |s| s.progress = Some((analysis.sampled_keys, sample_limit)));

        let done = cursor == 0;
        let hit_limit = sample_limit > 0 && analysis.sampled_keys >= sample_limit;
        if done || hit_limit || ctx.cancel.load(Ordering::Relaxed) {
            analysis.complete = done;
            break;
        }
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
    }

    analysis.avg_ttl_secs = if ttl_count > 0 { ttl_sum / ttl_count as f64 } else { 0.0 };
    analysis.by_prefix = {
        let mut list: Vec<(String, u64, u64)> =
            buckets.into_iter().map(|(prefix, (keys, none))| (prefix, keys, none)).collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.1));
        list.truncate(200);
        list
    };
    analysis.finished_at = Some(chrono::Local::now());

    with_state(ctx, |s| {
        s.ttl = Some(analysis.clone());
        s.busy = None;
        s.progress = None;
    });
    ctx.cancel.store(false, Ordering::Relaxed);
}

fn stream_info(c: &mut redis::Connection, key: &str) -> redis::RedisResult<StreamInfo> {
    let raw: Value = redis::cmd("XINFO").arg("STREAM").arg(key).query(c)?;
    let map = value_map(&raw);
    let mut info = StreamInfo {
        key: key.to_string(),
        length: map.get("length").and_then(value_i64).unwrap_or(0),
        first_id: map.get("first-entry").map(stream_entry_id).unwrap_or_default(),
        last_id: map.get("last-generated-id").map(value_string).unwrap_or_default(),
        groups: Vec::new(),
    };
    let groups: Value = redis::cmd("XINFO").arg("GROUPS").arg(key).query(c)?;
    if let Value::Array(items) = groups {
        for item in items {
            let g = value_map(&item);
            info.groups.push(StreamGroup {
                name: g.get("name").map(value_string).unwrap_or_default(),
                consumers: g.get("consumers").and_then(value_i64).unwrap_or(0),
                pending: g.get("pending").and_then(value_i64).unwrap_or(0),
                last_delivered: g
                    .get("last-delivered-id")
                    .map(value_string)
                    .unwrap_or_default(),
                lag: g.get("lag").and_then(value_i64),
            });
        }
    }
    Ok(info)
}

// -------------------------------------------------------------- value glue

fn value_string(value: &Value) -> String {
    match value {
        Value::Nil => String::new(),
        Value::Int(i) => i.to_string(),
        Value::Double(d) => d.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::BulkString(bytes) => String::from_utf8_lossy(bytes).to_string(),
        Value::SimpleString(s) | Value::VerbatimString { text: s, .. } => s.clone(),
        Value::Okay => "OK".into(),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => items
            .iter()
            .map(value_string)
            .collect::<Vec<_>>()
            .join(" "),
        other => format!("{other:?}"),
    }
}

fn value_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Int(i) => Some(*i),
        Value::Double(d) => Some(*d as i64),
        Value::BulkString(bytes) => String::from_utf8_lossy(bytes).parse().ok(),
        Value::SimpleString(s) => s.parse().ok(),
        _ => None,
    }
}

/// Reads a RESP2 flat array or a RESP3 map into a lookup table.
fn value_map(value: &Value) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    match value {
        Value::Map(pairs) => {
            for (k, v) in pairs {
                map.insert(value_string(k), v.clone());
            }
        }
        Value::Array(items) => {
            for pair in items.chunks(2) {
                if pair.len() == 2 {
                    map.insert(value_string(&pair[0]), pair[1].clone());
                }
            }
        }
        _ => {}
    }
    map
}

fn stream_entry_id(value: &Value) -> String {
    match value {
        Value::Array(items) if !items.is_empty() => value_string(&items[0]),
        other => value_string(other),
    }
}

fn parse_stream_entries(value: &Value) -> Vec<(String, Vec<(String, String)>)> {
    let Value::Array(entries) = value else { return Vec::new() };
    entries
        .iter()
        .filter_map(|entry| {
            let Value::Array(parts) = entry else { return None };
            if parts.len() < 2 {
                return None;
            }
            let id = value_string(&parts[0]);
            let fields = match &parts[1] {
                Value::Array(flat) => flat
                    .chunks(2)
                    .filter(|pair| pair.len() == 2)
                    .map(|pair| (value_string(&pair[0]), truncate(&value_string(&pair[1]), 1024)))
                    .collect(),
                other => vec![("value".to_string(), value_string(other))],
            };
            Some((id, fields))
        })
        .collect()
}

fn parse_slowlog(value: &Value) -> Vec<SlowEntry> {
    let Value::Array(entries) = value else { return Vec::new() };
    entries
        .iter()
        .filter_map(|entry| {
            let Value::Array(parts) = entry else { return None };
            if parts.len() < 4 {
                return None;
            }
            let args: Vec<String> = match &parts[3] {
                Value::Array(items) => items.iter().map(value_string).collect(),
                other => vec![value_string(other)],
            };
            let (command, rest) = args
                .split_first()
                .map(|(head, tail)| (head.to_uppercase(), tail.join(" ")))
                .unwrap_or_default();
            Some(SlowEntry {
                id: value_i64(&parts[0]).unwrap_or(0),
                timestamp: value_i64(&parts[1]).unwrap_or(0),
                duration_us: value_i64(&parts[2]).unwrap_or(0),
                command,
                args: truncate(&rest, 512),
                client_addr: parts.get(4).map(value_string).unwrap_or_default(),
                client_name: parts.get(5).map(value_string).unwrap_or_default(),
            })
        })
        .collect()
}

// ------------------------------------------------------------------ helpers

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... [{} bytes total]", &text[..end], text.len())
}

fn ttl_of(c: &mut redis::Connection, key: &str) -> i64 {
    redis::cmd("TTL").arg(key).query(c).unwrap_or(-2)
}

fn key_summary(c: &mut redis::Connection, key: &str) -> String {
    let key_type: String = redis::cmd("TYPE").arg(key).query(c).unwrap_or_else(|_| "?".into());
    let ttl = ttl_of(c, key);
    let bytes: i64 = redis::cmd("MEMORY").arg("USAGE").arg(key).query(c).unwrap_or(-1);
    format!("type={key_type} ttl={ttl} bytes={bytes}")
}

fn read_string_preview(c: &mut redis::Connection, key: &str) -> Option<String> {
    let raw: Vec<u8> = redis::cmd("GETRANGE").arg(key).arg(0).arg(255).query(c).ok()?;
    if raw.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&raw).to_string())
}

fn with_state(ctx: &WorkerCtx, f: impl FnOnce(&mut ServerState)) {
    if let Ok(mut state) = ctx.state.lock() {
        f(&mut state);
    }
}

fn set_conn_state(ctx: &WorkerCtx, conn: ConnState) {
    with_state(ctx, |s| s.conn = conn.clone());
}

fn notice_err(ctx: &WorkerCtx, message: String) {
    with_state(ctx, |s| s.notices.push(Notice::error(message.clone())));
}

fn notice_info(ctx: &WorkerCtx, message: &str) {
    with_state(ctx, |s| s.notices.push(Notice::info(message)));
}

fn report<E: std::fmt::Display>(ctx: &WorkerCtx, result: Result<String, E>) {
    match result {
        Ok(message) => notice_info(ctx, &message),
        Err(e) => notice_err(ctx, redact(&e.to_string())),
    }
}

/// Writes an audit record for an administrative action (spec section 19).
fn audit<E: std::fmt::Display>(
    ctx: &WorkerCtx,
    action: &str,
    target: &str,
    before: Option<String>,
    after: Option<String>,
    result: Result<(), &E>,
) {
    let mut entry = crate::audit::AuditEntry::new(&ctx.cfg.name, action, target);
    entry.before = before;
    entry.after = after;
    if let Err(e) = result {
        entry = entry.failed(e.to_string());
    }
    if let Err(e) = crate::audit::record(&entry) {
        notice_err(ctx, format!("Audit write failed: {e}"));
    }
    with_state(ctx, |s| s.audit_dirty = true);
}
