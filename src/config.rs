//! Application + server connection configuration.
//!
//! Redis passwords are never written to `config.json`; they live in the Windows
//! Credential Manager via the `keyring` crate and are only held in memory while a
//! connection is being established.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const KEYRING_SERVICE: &str = "yRedis";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMethod {
    None,
    Password,
    UserPassword,
}

impl AuthMethod {
    pub fn label(self) -> &'static str {
        match self {
            AuthMethod::None => "None",
            AuthMethod::Password => "Password (requirepass)",
            AuthMethod::UserPassword => "Username + password (ACL)",
        }
    }
}

/// Local RBAC role. The desktop tool has a single OS user, so the role acts as a
/// guard rail over destructive operations and is recorded in the audit log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    Viewer,
    Operator,
    Admin,
    SuperAdmin,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Viewer, Role::Operator, Role::Admin, Role::SuperAdmin];

    pub fn label(self) -> &'static str {
        match self {
            Role::Viewer => "Viewer",
            Role::Operator => "Operator",
            Role::Admin => "Admin",
            Role::SuperAdmin => "Super Admin",
        }
    }

    /// TTL edits, alert acknowledgement.
    pub fn can_operate(self) -> bool {
        self >= Role::Operator
    }

    /// Key deletion, config writes, restart/shutdown, flush.
    pub fn can_admin(self) -> bool {
        self >= Role::Admin
    }

    /// Server connection management, security settings.
    pub fn can_manage_servers(self) -> bool {
        self >= Role::SuperAdmin
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// Skip certificate validation. Off by default; surfaced as a risk in the UI.
    pub tls_insecure: bool,
    pub username: String,
    pub auth: AuthMethod,
    pub db: i64,
    pub refresh_ms: u64,
    pub scan_count: usize,
    /// Seconds between automatic `CONFIG GET *` refreshes. 0 keeps the original
    /// behaviour: read once on connect and then only on demand.
    #[serde(default)]
    pub config_refresh_secs: u64,
    /// When set, the worker refuses every write/destructive command.
    pub read_only: bool,
    pub connect_timeout_ms: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            id: new_id(),
            name: "New server".into(),
            host: "127.0.0.1".into(),
            port: 6379,
            tls: false,
            tls_insecure: false,
            username: String::new(),
            auth: AuthMethod::None,
            db: 0,
            refresh_ms: 1000,
            scan_count: 500,
            config_refresh_secs: 0,
            read_only: true,
            connect_timeout_ms: 4000,
        }
    }
}

impl ServerConfig {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn load_password(&self) -> Option<String> {
        if self.auth == AuthMethod::None {
            return None;
        }
        keyring::Entry::new(KEYRING_SERVICE, &self.id)
            .ok()
            .and_then(|e| e.get_password().ok())
    }

    pub fn store_password(&self, password: &str) -> Result<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, &self.id)
            .context("open credential store")?;
        entry.set_password(password).context("store password")
    }

    pub fn delete_password(&self) {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, &self.id) {
            let _ = entry.delete_credential();
        }
    }
}

/// UI colour theme. `System` follows the Windows light/dark setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System];

    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::Dark => "Dark",
            ThemeChoice::Light => "Light",
            ThemeChoice::System => "Follow Windows",
        }
    }

    pub fn preference(self) -> egui::ThemePreference {
        match self {
            ThemeChoice::Dark => egui::ThemePreference::Dark,
            ThemeChoice::Light => egui::ThemePreference::Light,
            ThemeChoice::System => egui::ThemePreference::System,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub servers: Vec<ServerConfig>,
    pub role: Role,
    #[serde(default)]
    pub history_points: usize,
    #[serde(default)]
    pub host_metrics: bool,
    #[serde(default)]
    pub theme: ThemeChoice,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            role: Role::SuperAdmin,
            history_points: 20_000,
            host_metrics: true,
            theme: ThemeChoice::Dark,
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        match std::fs::read_to_string(config_path()) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).context("create config dir")?;
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("yRedis")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// Monotonic-ish unique id without pulling in a uuid dependency.
pub fn new_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}")
}

/// OS user recorded in audit entries.
pub fn current_user() -> String {
    std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".into())
}
