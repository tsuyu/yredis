//! Application state and frame loop.

use crate::advisor::{AdvisorThresholds, Investigate};
use crate::audit::AuditEntry;
use crate::config::{AppConfig, Role, ServerConfig};
use crate::host::{HostAgent, HostCmd};
use crate::metrics::TimeRange;
use crate::rds::{Cmd, KeySort, KeyType, Notice, ServerHandle};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Dashboard,
    Keys,
    Ttl,
    Memory,
    Slowlog,
    Commands,
    Clients,
    PubSub,
    Streams,
    Replication,
    Persistence,
    Config,
    Advisor,
    Host,
    Audit,
}

impl Tab {
    pub const ALL: [Tab; 15] = [
        Tab::Dashboard,
        Tab::Advisor,
        Tab::Keys,
        Tab::Ttl,
        Tab::Memory,
        Tab::Slowlog,
        Tab::Commands,
        Tab::Clients,
        Tab::PubSub,
        Tab::Streams,
        Tab::Replication,
        Tab::Persistence,
        Tab::Config,
        Tab::Host,
        Tab::Audit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Keys => "Keys",
            Tab::Ttl => "TTL",
            Tab::Memory => "Memory",
            Tab::Slowlog => "Slowlog",
            Tab::Commands => "Commands",
            Tab::Clients => "Clients",
            Tab::PubSub => "Pub/Sub",
            Tab::Streams => "Streams",
            Tab::Replication => "Replication",
            Tab::Persistence => "Persistence",
            Tab::Config => "Config",
            Tab::Advisor => "Why slow?",
            Tab::Host => "Windows host",
            Tab::Audit => "Audit log",
        }
    }
}

/// A queued destructive action awaiting confirmation (spec design principle 2).
pub struct Confirm {
    pub title: String,
    pub body: String,
    /// When set, the operator must type this exact phrase to enable the button.
    pub phrase: Option<String>,
    pub typed: String,
    pub server: usize,
    pub cmd: Cmd,
}

/// Scratch state for the key browser and inspector.
pub struct KeysUi {
    pub pattern: String,
    pub type_filter: Option<KeyType>,
    pub sort: KeySort,
    pub sort_desc: bool,
    pub selected: Option<String>,
    pub value_page: usize,
    pub ttl_input: String,
    pub rename_input: String,
    pub copy_input: String,
    pub edit_buffer: String,
    pub editing: bool,
    pub hash_field: String,
    pub min_memory_kb: f64,
    pub only_no_ttl: bool,
    pub filter_text: String,
}

impl Default for KeysUi {
    fn default() -> Self {
        Self {
            pattern: "*".into(),
            type_filter: None,
            sort: KeySort::Key,
            sort_desc: false,
            selected: None,
            value_page: 0,
            ttl_input: "3600".into(),
            rename_input: String::new(),
            copy_input: String::new(),
            edit_buffer: String::new(),
            editing: false,
            hash_field: String::new(),
            min_memory_kb: 0.0,
            only_no_ttl: false,
            filter_text: String::new(),
        }
    }
}

pub struct AnalysisUi {
    pub sample_limit: u64,
    pub prefix_depth: usize,
    pub full_scan: bool,
}

impl Default for AnalysisUi {
    fn default() -> Self {
        Self { sample_limit: 50_000, prefix_depth: 2, full_scan: false }
    }
}

pub struct App {
    pub cfg: AppConfig,
    pub servers: Vec<ServerHandle>,
    pub selected: Option<usize>,
    pub tab: Tab,
    pub host: HostAgent,
    pub audit: Vec<AuditEntry>,
    pub audit_filter: String,
    pub toasts: Vec<Notice>,
    pub confirm: Option<Confirm>,
    pub editor: Option<(Option<usize>, ServerConfig, String)>,
    pub thresholds: AdvisorThresholds,
    pub range: TimeRange,
    pub custom_range_mins: f64,
    pub keys_ui: KeysUi,
    pub analysis_ui: AnalysisUi,
    pub slow_threshold_ms: f64,
    pub config_search: String,
    pub config_group: Option<crate::rds::ConfigGroup>,
    pub config_edit: Option<(String, String)>,
    pub stream_key: String,
    pub service_name: String,
    pub event_source: String,
    pub show_settings: bool,
    pub last_audit_load: std::time::Instant,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        style(&cc.egui_ctx);
        let cfg = AppConfig::load();
        cc.egui_ctx.set_theme(cfg.theme.preference());
        crate::ui::sync_theme(&cc.egui_ctx);
        let servers = cfg
            .servers
            .iter()
            .map(|s| ServerHandle::spawn(s.clone(), cfg.history_points))
            .collect::<Vec<_>>();
        let selected = if servers.is_empty() { None } else { Some(0) };
        let host = HostAgent::spawn(cfg.history_points, Duration::from_secs(2));

        Self {
            cfg,
            servers,
            selected,
            tab: Tab::Dashboard,
            host,
            audit: crate::audit::tail(500),
            audit_filter: String::new(),
            toasts: Vec::new(),
            confirm: None,
            editor: None,
            thresholds: AdvisorThresholds::default(),
            range: TimeRange::Min5,
            custom_range_mins: 30.0,
            keys_ui: KeysUi::default(),
            analysis_ui: AnalysisUi::default(),
            slow_threshold_ms: 10.0,
            config_search: String::new(),
            config_group: None,
            config_edit: None,
            stream_key: String::new(),
            service_name: String::new(),
            event_source: "Redis".into(),
            show_settings: false,
            last_audit_load: std::time::Instant::now(),
        }
    }

    pub fn role(&self) -> Role {
        self.cfg.role
    }

    pub fn current(&self) -> Option<&ServerHandle> {
        self.selected.and_then(|i| self.servers.get(i))
    }

    /// Switches database on the selected server and remembers the choice, so a
    /// later reconnect opens the same database.
    pub fn select_db(&mut self, db: i64) {
        self.send_read(Cmd::SelectDb(db));
        if let Some(index) = self.selected
            && self.cfg.servers[index].db != db {
                self.cfg.servers[index].db = db;
                self.save();
            }
    }

    /// Sends a read-only command to the selected server.
    pub fn send_read(&self, cmd: Cmd) {
        if let Some(handle) = self.current() {
            handle.send_read(cmd);
        }
    }

    /// Sends a command through the policy gate.
    pub fn send(&self, cmd: Cmd) {
        let role = self.role();
        if let Some(handle) = self.current() {
            handle.send(cmd, role);
        }
    }

    /// Queues a destructive command behind a confirmation dialog.
    pub fn confirm(&mut self, title: &str, body: String, phrase: Option<String>, cmd: Cmd) {
        let Some(server) = self.selected else { return };
        self.confirm = Some(Confirm {
            title: title.to_string(),
            body,
            phrase,
            typed: String::new(),
            server,
            cmd,
        });
    }

    pub fn add_server(&mut self, cfg: ServerConfig) {
        self.servers.push(ServerHandle::spawn(cfg.clone(), self.cfg.history_points));
        self.cfg.servers.push(cfg.clone());
        self.selected = Some(self.servers.len() - 1);
        self.save();
        let entry = AuditEntry::new(&cfg.name, "SERVER ADDED", &cfg.endpoint());
        let _ = crate::audit::record(&entry);
        self.reload_audit();
    }

    pub fn update_server(&mut self, index: usize, cfg: ServerConfig) {
        let Some(old) = self.cfg.servers.get(index).cloned() else { return };
        // Restart the worker so it picks up the new endpoint or credentials.
        let handle = std::mem::replace(
            &mut self.servers[index],
            ServerHandle::spawn(cfg.clone(), self.cfg.history_points),
        );
        handle.shutdown();
        self.cfg.servers[index] = cfg.clone();
        self.save();
        let entry = AuditEntry::new(&cfg.name, "SERVER MODIFIED", &cfg.endpoint())
            .before(old.endpoint())
            .after(cfg.endpoint());
        let _ = crate::audit::record(&entry);
        self.reload_audit();
    }

    pub fn remove_server(&mut self, index: usize) {
        if index >= self.servers.len() {
            return;
        }
        let cfg = self.cfg.servers.remove(index);
        cfg.delete_password();
        let handle = self.servers.remove(index);
        handle.shutdown();
        self.selected = if self.servers.is_empty() {
            None
        } else {
            Some(index.min(self.servers.len() - 1))
        };
        self.save();
        let entry = AuditEntry::new(&cfg.name, "SERVER REMOVED", &cfg.endpoint());
        let _ = crate::audit::record(&entry);
        self.reload_audit();
    }

    pub fn save(&self) {
        if let Err(e) = self.cfg.save() {
            eprintln!("config save failed: {e}");
        }
    }

    pub fn reload_audit(&mut self) {
        self.audit = crate::audit::tail(500);
        self.last_audit_load = std::time::Instant::now();
    }

    /// Time window currently selected, as (from, to) unix seconds.
    pub fn window(&self) -> (f64, f64) {
        let to = crate::metrics::now_secs();
        let span = match self.range {
            TimeRange::Custom => self.custom_range_mins * 60.0,
            other => other.seconds(),
        };
        (to - span, to)
    }

    pub fn jump(&mut self, target: Investigate) {
        self.tab = match target {
            Investigate::Memory => Tab::Memory,
            Investigate::Keys => Tab::Keys,
            Investigate::Slowlog => Tab::Slowlog,
            Investigate::Clients => Tab::Clients,
            Investigate::Config => Tab::Config,
            Investigate::Persistence => Tab::Persistence,
            Investigate::Replication => Tab::Replication,
            Investigate::Ttl => Tab::Ttl,
            Investigate::Host => Tab::Host,
            Investigate::None => self.tab,
        };
    }

    /// Moves worker notices into the toast list and keeps the host agent pointed
    /// at the selected server's process.
    fn pump(&mut self) {
        let mut audit_dirty = false;
        let mut pid = None;
        for (index, handle) in self.servers.iter().enumerate() {
            if let Ok(mut state) = handle.state.lock() {
                for notice in state.take_notices() {
                    self.toasts.push(notice);
                }
                if state.audit_dirty {
                    state.audit_dirty = false;
                    audit_dirty = true;
                }
                if Some(index) == self.selected {
                    pid = state.info.int("process_id").map(|v| v as u32);
                }
            }
        }
        if self.toasts.len() > 40 {
            let excess = self.toasts.len() - 40;
            self.toasts.drain(0..excess);
        }
        if audit_dirty {
            self.reload_audit();
        }

        // Host metrics only describe the Redis process when Redis runs locally.
        let local = self
            .current()
            .map(|h| crate::host::is_local_endpoint(&h.cfg.host))
            .unwrap_or(false);
        self.host.send(HostCmd::TrackPid(if local { pid } else { None }));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump();
        crate::ui::sync_theme(ctx);

        crate::ui::servers::side_panel(self, ctx);
        crate::ui::top_bar(self, ctx);
        crate::ui::central(self, ctx);
        crate::ui::toasts(self, ctx);
        crate::ui::confirm_dialog(self, ctx);
        crate::ui::servers::editor_window(self, ctx);
        crate::ui::settings_window(self, ctx);

        // Repaint at the fastest refresh interval among connected servers.
        let interval = self
            .servers
            .iter()
            .filter_map(|h| h.state.lock().ok().map(|s| s.refresh_ms))
            .min()
            .unwrap_or(1000);
        ctx.request_repaint_after(Duration::from_millis(interval.clamp(100, 2000)));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.host.stop();
        for handle in self.servers.drain(..) {
            handle.cancel();
            handle.shutdown();
        }
    }
}

/// Installs spacing for both themes and the panel colours of each. Which one is
/// shown follows `AppConfig::theme` (see `ThemeChoice::preference`).
fn style(ctx: &egui::Context) {
    use egui::{Color32, Theme};
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
    });
    ctx.style_mut_of(Theme::Dark, |style| {
        style.visuals.panel_fill = Color32::from_rgb(18, 20, 24);
        style.visuals.window_fill = Color32::from_rgb(24, 27, 32);
        style.visuals.extreme_bg_color = Color32::from_rgb(13, 15, 18);
    });
    ctx.style_mut_of(Theme::Light, |style| {
        style.visuals.panel_fill = Color32::from_rgb(244, 245, 247);
        style.visuals.window_fill = Color32::from_rgb(252, 252, 253);
        style.visuals.extreme_bg_color = Color32::WHITE;
    });
}
