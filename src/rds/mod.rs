//! Redis access layer: one worker thread per configured server.

pub mod model;
pub mod parse;
pub mod state;
pub mod worker;

pub use model::*;
pub use state::{DatabaseRow, Notice, NoticeLevel, ServerState};
pub use worker::Cmd;

use crate::config::{Role, ServerConfig};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

/// Owner-side handle for a server worker.
pub struct ServerHandle {
    pub cfg: ServerConfig,
    pub state: Arc<Mutex<ServerState>>,
    tx: Sender<Cmd>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ServerHandle {
    pub fn spawn(cfg: ServerConfig, history_points: usize) -> Self {
        let state = Arc::new(Mutex::new(ServerState::new(
            history_points,
            cfg.refresh_ms,
            cfg.read_only,
            cfg.db,
            cfg.scan_count,
        )));
        if let Ok(mut state) = state.lock() {
            state.config_refresh_secs = cfg.config_refresh_secs;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let ctx = worker::WorkerCtx {
            cfg: cfg.clone(),
            state: Arc::clone(&state),
            cancel: Arc::clone(&cancel),
        };
        let name = format!("redis-{}", cfg.name);
        let thread = std::thread::Builder::new()
            .name(name)
            .spawn(move || worker::run(ctx, rx))
            .ok();
        Self { cfg, state, tx, cancel, thread }
    }

    /// Queues a command. Write commands are rejected here when the connection is
    /// marked read-only or the active role lacks the permission; the refusal is
    /// recorded in the audit log.
    pub fn send(&self, cmd: Cmd, role: Role) {
        if let Some(reason) = self.refusal(&cmd, role) {
            let entry = crate::audit::AuditEntry::new(&self.cfg.name, action_of(&cmd), &target_of(&cmd))
                .denied(reason.clone());
            let _ = crate::audit::record(&entry);
            if let Ok(mut state) = self.state.lock() {
                state.notices.push(Notice::error(format!("Refused: {reason}")));
                state.audit_dirty = true;
            }
            return;
        }
        let _ = self.tx.send(cmd);
    }

    /// Sends a command that carries no policy risk (reads, polling).
    pub fn send_read(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    fn refusal(&self, cmd: &Cmd, role: Role) -> Option<String> {
        let (needs_write, needs_admin, needs_operator) = match cmd {
            Cmd::SetTtl { .. } | Cmd::PersistKey { .. } => (true, false, true),
            Cmd::DeleteKey { .. }
            | Cmd::RenameKey { .. }
            | Cmd::CopyKey { .. }
            | Cmd::SetStringValue { .. }
            | Cmd::SetHashField { .. }
            | Cmd::ConfigSet { .. }
            | Cmd::FlushDb { .. }
            | Cmd::BgSave
            | Cmd::BgRewriteAof
            | Cmd::SlowlogReset
            | Cmd::Shutdown { .. } => (true, true, true),
            _ => (false, false, false),
        };
        if !needs_write {
            return None;
        }
        let read_only = self.state.lock().map(|s| s.read_only).unwrap_or(true);
        if read_only {
            return Some("connection is read-only (spec: read-only by default)".into());
        }
        if needs_admin && !role.can_admin() {
            return Some(format!("role {} may not perform this action", role.label()));
        }
        if needs_operator && !role.can_operate() {
            return Some(format!("role {} may not perform this action", role.label()));
        }
        None
    }

    /// Requests cancellation of the running scan or analysis.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Pushes UI-side settings down to the worker.
    pub fn sync_settings(&self, cfg: &ServerConfig) {
        if let Ok(mut state) = self.state.lock() {
            state.refresh_ms = cfg.refresh_ms;
            state.read_only = cfg.read_only;
            state.scan_count = cfg.scan_count;
            state.config_refresh_secs = cfg.config_refresh_secs;
        }
    }

    pub fn shutdown(mut self) {
        self.cancel();
        let _ = self.tx.send(Cmd::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn action_of(cmd: &Cmd) -> &'static str {
    match cmd {
        Cmd::DeleteKey { .. } => "DELETE KEY",
        Cmd::RenameKey { .. } => "RENAME KEY",
        Cmd::CopyKey { .. } => "DUPLICATE KEY",
        Cmd::SetTtl { .. } => "SET TTL",
        Cmd::PersistKey { .. } => "REMOVE TTL",
        Cmd::SetStringValue { .. } | Cmd::SetHashField { .. } => "MODIFY KEY",
        Cmd::ConfigSet { .. } => "CONFIG CHANGED",
        Cmd::FlushDb { .. } => "FLUSH DATABASE",
        Cmd::BgSave => "BACKUP CREATED",
        Cmd::BgRewriteAof => "AOF REWRITE",
        Cmd::SlowlogReset => "SLOWLOG RESET",
        Cmd::Shutdown { .. } => "REDIS SHUTDOWN",
        _ => "READ",
    }
}

fn target_of(cmd: &Cmd) -> String {
    match cmd {
        Cmd::DeleteKey { key } | Cmd::PersistKey { key } | Cmd::SetTtl { key, .. } => key.clone(),
        Cmd::RenameKey { from, .. } | Cmd::CopyKey { from, .. } => from.clone(),
        Cmd::SetStringValue { key, .. } => key.clone(),
        Cmd::SetHashField { key, field, .. } => format!("{key}[{field}]"),
        Cmd::ConfigSet { name, .. } => name.clone(),
        Cmd::FlushDb { db } => format!("db{db}"),
        _ => "-".to_string(),
    }
}
