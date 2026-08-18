//! Append-only audit log for administrative actions (spec §19).

use crate::config::{current_user, data_dir};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditResult {
    Success,
    Failure,
    Denied,
}

impl AuditResult {
    pub fn label(self) -> &'static str {
        match self {
            AuditResult::Success => "SUCCESS",
            AuditResult::Failure => "FAILURE",
            AuditResult::Denied => "DENIED",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditEntry {
    pub request_id: String,
    pub timestamp: DateTime<Local>,
    pub user: String,
    pub server: String,
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub before: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
    pub result: AuditResult,
    #[serde(default)]
    pub error: Option<String>,
}

impl AuditEntry {
    pub fn new(server: &str, action: &str, target: &str) -> Self {
        Self {
            request_id: crate::config::new_id(),
            timestamp: Local::now(),
            user: current_user(),
            server: server.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            before: None,
            after: None,
            result: AuditResult::Success,
            error: None,
        }
    }

    pub fn before(mut self, value: impl Into<String>) -> Self {
        self.before = Some(value.into());
        self
    }

    pub fn after(mut self, value: impl Into<String>) -> Self {
        self.after = Some(value.into());
        self
    }

    pub fn failed(mut self, error: impl Into<String>) -> Self {
        self.result = AuditResult::Failure;
        self.error = Some(error.into());
        self
    }

    pub fn denied(mut self, reason: impl Into<String>) -> Self {
        self.result = AuditResult::Denied;
        self.error = Some(reason.into());
        self
    }
}

pub fn log_path() -> PathBuf {
    data_dir().join("audit.jsonl")
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Writes one JSONL record. Never fails the caller's operation: an audit write
/// error is reported through the returned `Result` for surfacing in the UI.
pub fn record(entry: &AuditEntry) -> std::io::Result<()> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    let line = serde_json::to_string(entry).unwrap_or_default();
    writeln!(file, "{line}")
}

/// Reads the most recent `limit` entries, newest first.
pub fn tail(limit: usize) -> Vec<AuditEntry> {
    let Ok(text) = std::fs::read_to_string(log_path()) else {
        return Vec::new();
    };
    let mut entries: Vec<AuditEntry> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    entries.reverse();
    entries.truncate(limit);
    entries
}
