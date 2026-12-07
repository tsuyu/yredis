//! Replication, persistence, configuration and the Windows host view
//! (spec sections 14, 15, 16, 22).

use super::{dot, metric, require_connection, section, amber, dim, green, red};
use crate::app::App;
use crate::host::HostCmd;
use crate::rds::{config_is_dangerous, config_needs_restart, Cmd, ConfigEntry, ConfigGroup, Notice};
use crate::util::{ago, ellipsize, fmt_bytes, fmt_count, fmt_duration, fmt_percent, fmt_unix};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::sync::Arc;

// ------------------------------------------------------------- replication

pub fn replication_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (info, replicas) = {
        let Ok(state) = shared.lock() else { return };
        (state.info.clone(), state.replicas.clone())
    };

    let role = info.role().to_string();
    ui.horizontal_wrapped(|ui| {
        metric(ui, "Role", role.to_uppercase(), Some(info.text("redis_mode").to_string()), green());
        metric(ui, "Replication offset", fmt_count(info.num("master_repl_offset").unwrap_or(0.0)), Some(format!("id {}", ellipsize(info.text("master_replid"), 16))), dim());
        if role == "master" {
            metric(ui, "Connected replicas", fmt_count(replicas.len() as f64), Some(format!("min-replicas-to-write {}", info.text("min_slaves_to_write"))), green());
        } else {
            let link = info.text("master_link_status").to_string();
            metric(ui, "Master link", link.to_uppercase(), Some(format!("{}:{}", info.text("master_host"), info.text("master_port"))), if link == "up" { green() } else { red() });
            metric(ui, "Last IO", format!("{}s ago", info.text("master_last_io_seconds_ago")), Some(format!("sync in progress {}", info.text("master_sync_in_progress"))), dim());
            metric(ui, "Read-only replica", info.text("slave_read_only").to_string(), Some(format!("priority {}", info.text("slave_priority"))), dim());
        }
        metric(ui, "Backlog", fmt_bytes(info.num("repl_backlog_size").unwrap_or(0.0)), Some(format!("active {}", info.text("repl_backlog_active"))), dim());
    });

    if role == "master" {
        section(ui, "Replicas");
        if replicas.is_empty() {
            ui.label(RichText::new("No replicas are attached to this master.").color(dim()));
        }
        for replica in &replicas {
            let lagging = replica.lag_secs >= app.thresholds.replica_lag_secs;
            let online = replica.state == "online";
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    dot(ui, if !online || lagging { red() } else { green() });
                    ui.label(RichText::new(format!("{}:{}", replica.ip, replica.port)).strong());
                    ui.label(RichText::new(format!("state {}", replica.state)).color(if online { dim() } else { red() }));
                    ui.label(RichText::new(format!("lag {}s", replica.lag_secs)).color(if lagging { red() } else { dim() }));
                    ui.label(RichText::new(format!("offset {}", fmt_count(replica.offset as f64))).color(dim()));
                    let behind = info.num("master_repl_offset").unwrap_or(0.0) - replica.offset as f64;
                    if behind > 0.0 {
                        ui.label(RichText::new(format!("{} bytes behind", fmt_count(behind))).color(amber()));
                    }
                });
            });
        }
        section(ui, "Replica lag over time");
        super::range_picker(app, ui);
        let window = app.window();
        let Ok(state) = shared.lock() else { return };
        super::chart(ui, &state, "repl-lag", 140.0, window, &[("replica_lag", "worst replica lag (s)", amber())], |v| format!("{v:.0}s"));
    } else if role == "slave" {
        section(ui, "Replication link");
        egui::Grid::new("repl-detail").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            super::kv(ui, "Master", format!("{}:{}", info.text("master_host"), info.text("master_port")));
            super::kv(ui, "Link status", info.text("master_link_status"));
            super::kv(ui, "Sync in progress", info.text("master_sync_in_progress"));
            super::kv(ui, "Last IO seconds ago", info.text("master_last_io_seconds_ago"));
            super::kv(ui, "Replica read only", info.text("slave_read_only"));
            super::kv(ui, "Replica repl offset", info.text("slave_repl_offset"));
        });
        if info.text("master_link_status") != "up" {
            ui.label(
                RichText::new("This replica is not receiving updates from its master; reads served here are stale.")
                    .color(red()),
            );
        }
    }
}

// ------------------------------------------------------------- persistence

pub fn persistence_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let info = {
        let Ok(state) = shared.lock() else { return };
        state.info.clone()
    };

    let rdb_ok = info.text("rdb_last_bgsave_status") == "ok";
    let aof_enabled = info.int("aof_enabled").unwrap_or(0) == 1;
    let aof_ok = info.text("aof_last_write_status") == "ok";
    let last_save = info.int("rdb_last_save_time").unwrap_or(0);
    let save_age = chrono::Local::now().timestamp() - last_save;

    ui.horizontal_wrapped(|ui| {
        metric(ui, "RDB", if rdb_ok { "HEALTHY" } else { "FAILING" }.into(), Some(format!("last save {}", fmt_duration(save_age))), if rdb_ok { green() } else { red() });
        metric(ui, "AOF", if !aof_enabled { "OFF".into() } else if aof_ok { "HEALTHY".to_string() } else { "FAILING".into() }, Some(format!("rewrite {}", if info.int("aof_rewrite_in_progress").unwrap_or(0) == 1 { "running" } else { "idle" })), if !aof_enabled { amber() } else if aof_ok { green() } else { red() });
        metric(ui, "Changes since save", fmt_count(info.num("rdb_changes_since_last_save").unwrap_or(0.0)), Some(format!("loading {}", info.text("loading"))), dim());
        metric(ui, "Last save duration", format!("{}s", info.text("rdb_last_bgsave_time_sec")), Some(format!("current {}s", info.text("rdb_current_bgsave_time_sec"))), dim());
    });

    section(ui, "RDB");
    egui::Grid::new("rdb").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        super::kv(ui, "Last save", fmt_unix(last_save));
        super::kv(ui, "Last save status", info.text("rdb_last_bgsave_status"));
        super::kv(ui, "Last save duration", format!("{} s", info.text("rdb_last_bgsave_time_sec")));
        super::kv(ui, "Background save in progress", info.text("rdb_bgsave_in_progress"));
        super::kv(ui, "Changes since last save", info.text("rdb_changes_since_last_save"));
        super::kv(ui, "Last COW size", fmt_bytes(info.num("rdb_last_cow_size").unwrap_or(0.0)));
        super::kv(ui, "RDB last load keys", info.text("rdb_last_load_keys_loaded"));
    });

    section(ui, "AOF");
    egui::Grid::new("aof").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        super::kv(ui, "Enabled", if aof_enabled { "yes" } else { "no" });
        super::kv(ui, "Last write status", info.text("aof_last_write_status"));
        super::kv(ui, "Last rewrite status", info.text("aof_last_bgrewrite_status"));
        super::kv(ui, "Rewrite in progress", info.text("aof_rewrite_in_progress"));
        super::kv(ui, "Rewrite scheduled", info.text("aof_rewrite_scheduled"));
        super::kv(ui, "Current size", fmt_bytes(info.num("aof_current_size").unwrap_or(0.0)));
        super::kv(ui, "Base size", fmt_bytes(info.num("aof_base_size").unwrap_or(0.0)));
        super::kv(ui, "Pending rewrite", info.text("aof_pending_rewrite"));
        super::kv(ui, "Pending fsync", info.text("aof_pending_bio_fsync"));
        super::kv(ui, "Buffer length", fmt_bytes(info.num("aof_buffer_length").unwrap_or(0.0)));
        super::kv(ui, "Delayed fsync", info.text("aof_delayed_fsync"));
    });

    if aof_enabled {
        let base = info.num("aof_base_size").unwrap_or(0.0);
        let current = info.num("aof_current_size").unwrap_or(0.0);
        if base > 0.0 {
            let growth = (current / base - 1.0) * 100.0;
            ui.label(
                RichText::new(format!(
                    "AOF has grown {growth:.0}% over its base size; auto-aof-rewrite-percentage decides when Redis rewrites it."
                ))
                .color(dim()),
            );
        }
    }

    section(ui, "Manual operations");
    let admin = app.role().can_admin();
    let read_only = app.selected.and_then(|i| app.cfg.servers.get(i)).map(|c| c.read_only).unwrap_or(true);
    ui.add_enabled_ui(admin && !read_only, |ui| {
        ui.horizontal(|ui| {
            if ui.button("BGSAVE").clicked() {
                app.confirm(
                    "Trigger background save",
                    "BGSAVE forks the Redis process to write an RDB snapshot. On a large dataset the fork briefly doubles memory use.".into(),
                    None,
                    Cmd::BgSave,
                );
            }
            if ui.button("BGREWRITEAOF").clicked() {
                app.confirm(
                    "Rewrite the AOF",
                    "BGREWRITEAOF forks the Redis process to compact the append-only file. It competes with normal traffic for disk IO.".into(),
                    None,
                    Cmd::BgRewriteAof,
                );
            }
        });
    });
    if read_only {
        ui.label(RichText::new("Connection is read-only.").color(dim()).small());
    } else if !admin {
        ui.label(RichText::new("Requires Admin role.").color(dim()).small());
    }
    ui.label(
        RichText::new(
            "Snapshot files stay on the Redis host; copying them off the machine is outside what \
             this tool does.",
        )
        .color(dim())
        .small(),
    );
}

// ------------------------------------------------------------------ config

pub fn config_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (entries, unsupported, loaded_at) = {
        let Ok(state) = shared.lock() else { return };
        (state.config.clone(), state.unsupported.clone(), state.config_loaded_at)
    };

    if super::unsupported_banner(
        ui,
        &unsupported,
        "CONFIG GET",
        "Configuration cannot be read or changed from here. Values normally taken from CONFIG          (such as the database count) fall back to what INFO reports.",
    ) {
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Search").color(dim()));
        ui.add(egui::TextEdit::singleline(&mut app.config_search).desired_width(200.0).hint_text("maxmemory"));
        if ui.selectable_label(app.config_group.is_none(), "All").clicked() {
            app.config_group = None;
        }
        for group in ConfigGroup::ALL {
            if ui.selectable_label(app.config_group == Some(group), group.label()).clicked() {
                app.config_group = Some(group);
            }
        }
        if ui.button("Reload").clicked() {
            app.send_read(Cmd::LoadConfig);
        }
    });

    ui.horizontal_wrapped(|ui| {
        config_auto_refresh(app, ui);
        ui.separator();
        if ui
            .button("Export JSON")
            .on_hover_text("Writes every parameter, not only the filtered ones, to the exports folder")
            .clicked()
        {
            export_config(app, &entries, ExportFormat::Json);
        }
        if ui
            .button("Export .conf")
            .on_hover_text("Same values as redis.conf directives, ready to diff against a config file")
            .clicked()
        {
            export_config(app, &entries, ExportFormat::Conf);
        }
        ui.separator();
        ui.label(
            RichText::new(match loaded_at {
                Some(at) => format!("Read {} ago", ago(at)),
                None => "Not read yet".to_string(),
            })
            .color(dim())
            .small(),
        );
    });

    let needle = app.config_search.to_lowercase();
    let visible: Vec<_> = entries
        .iter()
        .filter(|entry| {
            (needle.is_empty() || entry.name.contains(&needle) || entry.value.to_lowercase().contains(&needle))
                && app.config_group.is_none_or(|g| g == entry.group)
        })
        .cloned()
        .collect();

    let admin = app.role().can_admin();
    let read_only = app.selected.and_then(|i| app.cfg.servers.get(i)).map(|c| c.read_only).unwrap_or(true);
    ui.label(
        RichText::new(format!(
            "{} of {} parameters. CONFIG SET applies immediately and is not written to the config file; \
             parameters marked restart only take effect after a Redis restart.",
            visible.len(),
            entries.len()
        ))
        .color(dim())
        .small(),
    );

    let mut edit_request: Option<(String, String)> = None;
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("config")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::auto().at_least(230.0))
        .column(Column::remainder().at_least(200.0))
        .column(Column::auto().at_least(110.0))
        .column(Column::auto().at_least(120.0))
        .column(Column::auto().at_least(70.0))
        .header(20.0, |mut header| {
            for label in ["Parameter", "Value", "Group", "Notes", ""] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(20.0, visible.len(), |mut row| {
                let entry = &visible[row.index()];
                let secret = config_is_secret(&entry.name);
                row.col(|ui| {
                    ui.label(RichText::new(&entry.name).color(green()));
                });
                row.col(|ui| {
                    let shown = if secret && !entry.value.is_empty() {
                        "<set, hidden>".to_string()
                    } else if entry.value.is_empty() {
                        "(empty)".to_string()
                    } else {
                        ellipsize(&entry.value, 70)
                    };
                    ui.label(shown).on_hover_text(if secret { "Hidden by this tool".to_string() } else { entry.value.clone() });
                });
                row.col(|ui| {
                    ui.label(RichText::new(entry.group.label()).color(dim()).small());
                });
                row.col(|ui| {
                    if config_needs_restart(&entry.name) {
                        ui.label(RichText::new("restart required").color(amber()).small());
                    } else if config_is_dangerous(&entry.name) {
                        ui.label(RichText::new("high impact").color(amber()).small());
                    }
                });
                row.col(|ui| {
                    ui.add_enabled_ui(admin && !read_only, |ui| {
                        if ui.small_button("Edit").clicked() {
                            edit_request = Some((entry.name.clone(), entry.value.clone()));
                        }
                    });
                });
            });
        });

    if let Some(request) = edit_request {
        app.config_edit = Some(request);
    }
    config_editor(app, ui);
}

/// Interval picker for the background `CONFIG GET *` refresh. The choice is
/// stored per server, so it survives a reconnect.
fn config_auto_refresh(app: &mut App, ui: &mut Ui) {
    const CHOICES: [(u64, &str); 5] =
        [(0, "Off"), (30, "30s"), (60, "1m"), (300, "5m"), (900, "15m")];
    let Some(index) = app.selected else { return };
    let Some(current) = app.cfg.servers.get(index).map(|c| c.config_refresh_secs) else { return };
    let label = CHOICES
        .iter()
        .find(|(secs, _)| *secs == current)
        .map(|(_, label)| *label)
        .unwrap_or("Custom");

    let mut chosen = current;
    ui.label(RichText::new("Auto refresh").color(dim()));
    egui::ComboBox::from_id_salt("config_auto_refresh")
        .selected_text(label)
        .width(80.0)
        .show_ui(ui, |ui| {
            for (secs, text) in CHOICES {
                ui.selectable_value(&mut chosen, secs, text);
            }
        });
    if chosen != current {
        app.cfg.servers[index].config_refresh_secs = chosen;
        app.servers[index].sync_settings(&app.cfg.servers[index]);
        app.save();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Json,
    Conf,
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            ExportFormat::Json => "json",
            ExportFormat::Conf => "conf",
        }
    }
}

/// Parameters holding a credential. Masked in the table and in exports, so a
/// config dump can be attached to a ticket without leaking the password.
fn config_is_secret(name: &str) -> bool {
    name.contains("pass") || name.contains("auth")
}

const SECRET_PLACEHOLDER: &str = "<set, hidden>";

fn config_export_text(server: &str, entries: &[ConfigEntry], format: ExportFormat) -> String {
    let masked = |entry: &ConfigEntry| {
        if config_is_secret(&entry.name) && !entry.value.is_empty() {
            SECRET_PLACEHOLDER.to_string()
        } else {
            entry.value.clone()
        }
    };
    let now = chrono::Local::now().to_rfc3339();
    match format {
        ExportFormat::Json => {
            let parameters: Vec<serde_json::Value> = entries
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "name": entry.name,
                        "value": masked(entry),
                        "group": entry.group.label(),
                        "secret": config_is_secret(&entry.name),
                        "restart_required": config_needs_restart(&entry.name),
                        "high_impact": config_is_dangerous(&entry.name),
                    })
                })
                .collect();
            let document = serde_json::json!({
                "server": server,
                "exported_at": now,
                "parameter_count": entries.len(),
                "secrets_masked": true,
                "parameters": parameters,
            });
            serde_json::to_string_pretty(&document).unwrap_or_default()
        }
        ExportFormat::Conf => {
            let mut out = format!(
                "# CONFIG GET * from {server}\n# Exported {now} by yRedis\n# Secret values are masked.\n"
            );
            for entry in entries {
                let value = masked(entry);
                // Empty and multi-word values need quoting to stay valid config
                // directives; a masked one is commented out rather than quoted.
                if config_is_secret(&entry.name) && !entry.value.is_empty() {
                    out.push_str(&format!("# {} {}\n", entry.name, SECRET_PLACEHOLDER));
                } else if value.is_empty() || value.contains(' ') {
                    out.push_str(&format!("{} \"{}\"\n", entry.name, value));
                } else {
                    out.push_str(&format!("{} {}\n", entry.name, value));
                }
            }
            out
        }
    }
}

/// Writes every parameter to the exports folder and records the export in the
/// audit log, the same way a key export is recorded.
fn export_config(app: &mut App, entries: &[ConfigEntry], format: ExportFormat) {
    let Some(server) = app.current().map(|h| h.cfg.name.clone()) else { return };
    if entries.is_empty() {
        app.toasts.push(Notice::error("No configuration loaded yet"));
        return;
    }
    let text = config_export_text(&server, entries, format);
    let dir = crate::config::data_dir().join("exports");
    let name = format!(
        "config-{}-{}.{}",
        sanitize_name(&server),
        chrono::Local::now().format("%Y%m%d-%H%M%S"),
        format.extension()
    );
    let path = dir.join(name);
    let result = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, text));

    let mut entry = crate::audit::AuditEntry::new(&server, "EXPORT CONFIG", "CONFIG GET *")
        .after(path.display().to_string());
    match &result {
        Ok(()) => {
            app.toasts.push(Notice::info(format!(
                "Exported {} parameters to {}",
                entries.len(),
                path.display()
            )));
        }
        Err(e) => {
            entry = entry.failed(e.to_string());
            app.toasts.push(Notice::error(format!("Export failed: {e}")));
        }
    }
    if crate::audit::record(&entry).is_ok() {
        app.reload_audit();
    }
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(60)
        .collect()
}

fn config_editor(app: &mut App, ui: &mut Ui) {
    let Some((name, mut value)) = app.config_edit.take() else { return };
    let mut keep = true;
    let mut apply = false;

    egui::Window::new(format!("Set {name}"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ui.ctx(), |ui| {
            ui.set_min_width(420.0);
            ui.label(RichText::new(&name).color(green()).strong());
            ui.add(egui::TextEdit::singleline(&mut value).desired_width(f32::INFINITY));
            if config_needs_restart(&name) {
                ui.label(RichText::new("This parameter only takes effect after Redis restarts.").color(amber()).small());
            }
            if config_is_dangerous(&name) {
                ui.label(
                    RichText::new("High impact: a wrong value here can stop Redis accepting writes or expose it on the network.")
                        .color(red())
                        .small(),
                );
            }
            ui.label(
                RichText::new("CONFIG SET changes the running server only; the change is recorded in the audit log.")
                    .color(dim())
                    .small(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Apply").clicked() {
                    apply = true;
                    keep = false;
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
        });

    if apply {
        let dangerous = config_is_dangerous(&name);
        let cmd = Cmd::ConfigSet { name: name.clone(), value: value.clone() };
        if dangerous {
            app.confirm(
                "Change configuration",
                format!("Sets {name} to '{value}' on the running server."),
                Some("APPLY".into()),
                cmd,
            );
        } else {
            app.send(cmd);
        }
        return;
    }
    if keep {
        app.config_edit = Some((name, value));
    }
}

// -------------------------------------------------------------- windows host

pub fn host_view(app: &mut App, ui: &mut Ui) {
    let snapshot = app.host.snapshot.lock().ok().map(|s| s.clone()).unwrap_or_default();
    let local = app.current().map(|h| crate::host::is_local_endpoint(&h.cfg.host)).unwrap_or(false);

    ui.horizontal_wrapped(|ui| {
        metric(ui, "Host", if snapshot.hostname.is_empty() { "-".into() } else { snapshot.hostname.clone() }, Some(snapshot.os.clone()), green());
        metric(ui, "CPU", format!("{:.0}%", snapshot.cpu_percent), Some(format!("{} logical cores", snapshot.cpu_cores)), if snapshot.cpu_percent > 85.0 { amber() } else { green() });
        metric(
            ui,
            "Memory",
            format!("{} / {}", fmt_bytes(snapshot.memory_used as f64), fmt_bytes(snapshot.memory_total as f64)),
            Some(fmt_percent(snapshot.memory_used as f64 / snapshot.memory_total.max(1) as f64)),
            dim(),
        );
        metric(ui, "Network", format!("{}/s in", fmt_bytes(snapshot.net_in_rate)), Some(format!("{}/s out", fmt_bytes(snapshot.net_out_rate))), dim());
        metric(
            ui,
            "Swap",
            if snapshot.swap_total == 0 {
                "none".to_string()
            } else {
                format!("{} / {}", fmt_bytes(snapshot.swap_used as f64), fmt_bytes(snapshot.swap_total as f64))
            },
            Some("paging file".into()),
            if snapshot.swap_total > 0 && snapshot.swap_used * 4 > snapshot.swap_total { amber() } else { dim() },
        );
        metric(ui, "Host uptime", fmt_duration(snapshot.uptime_secs as i64), snapshot.updated_at.map(ago), dim());
    });

    if !local {
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "The selected Redis server is not on this machine. Host and process metrics below \
                 describe the machine running this tool, not the Redis host.",
            )
            .color(amber()),
        );
    }

    section(ui, "Redis process");
    match &snapshot.process {
        Some(process) => {
            egui::Grid::new("proc").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                super::kv(ui, "PID", process.pid.to_string());
                super::kv(ui, "Name", process.name.clone());
                super::kv(ui, "Executable", process.exe.clone());
                super::kv(ui, "CPU", format!("{:.1}%", process.cpu_percent));
                super::kv(ui, "Working set", fmt_bytes(process.memory_bytes as f64));
                super::kv(ui, "Virtual memory", fmt_bytes(process.virtual_bytes as f64));
                super::kv(ui, "Uptime", fmt_duration(process.uptime_secs as i64));
                super::kv(ui, "Disk read", fmt_bytes(process.disk_read_bytes as f64));
                super::kv(ui, "Disk written", fmt_bytes(process.disk_write_bytes as f64));
                super::kv(ui, "Handles", process.handles.map(|v| v.to_string()).unwrap_or_else(|| "-".into()));
                super::kv(ui, "Threads", process.threads.map(|v| v.to_string()).unwrap_or_else(|| "-".into()));
            });
        }
        None => {
            ui.label(
                RichText::new(if local {
                    "Waiting for the Redis process id from INFO."
                } else {
                    "Not tracked: Redis runs on another host."
                })
                .color(dim()),
            );
        }
    }

    section(ui, "Windows service");
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut app.service_name).desired_width(180.0).hint_text("Redis"));
        if ui.button("Track").clicked() {
            let name = app.service_name.trim().to_string();
            app.host.send(HostCmd::TrackService(if name.is_empty() { None } else { Some(name) }));
        }
        if ui.button("Discover").clicked() {
            let found = crate::host::discover_redis_services();
            match found.first() {
                Some(name) => {
                    app.service_name = name.clone();
                    app.host.send(HostCmd::TrackService(Some(name.clone())));
                    app.toasts.push(crate::rds::Notice::info(format!("Found service {name}")));
                }
                None => app.toasts.push(crate::rds::Notice::error("No service with 'redis' in its name")),
            }
        }
    });
    if let Some(service) = &snapshot.service {
        ui.horizontal(|ui| {
            let running = service.state.eq_ignore_ascii_case("running");
            dot(ui, if running { green() } else { red() });
            ui.label(RichText::new(&service.name).strong());
            ui.label(RichText::new(&service.state).color(if running { green() } else { red() }));
            ui.label(RichText::new(format!("startup {}", service.start_type)).color(dim()));
        });
    }

    section(ui, "Disks");
    egui::Grid::new("disks").num_columns(4).striped(true).show(ui, |ui| {
        for label in ["Mount", "Total", "Free", "Used"] {
            ui.label(RichText::new(label).strong());
        }
        ui.end_row();
        for disk in &snapshot.disks {
            ui.label(&disk.mount);
            ui.label(fmt_bytes(disk.total_bytes as f64));
            ui.label(fmt_bytes(disk.available_bytes as f64));
            let used = disk.used_ratio();
            ui.add(egui::ProgressBar::new(used as f32).text(fmt_percent(used)).desired_height(12.0));
            ui.end_row();
        }
    });

    section(ui, "Windows Event Log");
    ui.horizontal(|ui| {
        ui.label(RichText::new("Provider").color(dim()));
        ui.add(egui::TextEdit::singleline(&mut app.event_source).desired_width(140.0));
        if ui.button("Fetch last 20").clicked() {
            app.host.send(HostCmd::FetchEvents { source: app.event_source.clone(), max: 20 });
        }
        ui.label(RichText::new("Reads the Application log for the given provider.").color(dim()).small());
    });
    if snapshot.events.is_empty() {
        ui.label(RichText::new("No entries loaded.").color(dim()).small());
    } else {
        TableBuilder::new(ui)
            .id_salt("events")
            .striped(true)
            .max_scroll_height(220.0)
            .column(Column::auto().at_least(150.0))
            .column(Column::auto().at_least(90.0))
            .column(Column::remainder().at_least(300.0))
            .header(20.0, |mut header| {
                for label in ["Time", "Level", "Message"] {
                    header.col(|ui| {
                        ui.label(RichText::new(label).strong());
                    });
                }
            })
            .body(|body| {
                body.rows(18.0, snapshot.events.len(), |mut row| {
                    let event = &snapshot.events[row.index()];
                    row.col(|ui| {
                        ui.label(RichText::new(&event.time).small());
                    });
                    row.col(|ui| {
                        let color = match event.level.as_str() {
                            "Error" | "Critical" => red(),
                            "Warning" => amber(),
                            _ => dim(),
                        };
                        ui.label(RichText::new(&event.level).color(color).small());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(ellipsize(&event.message, 160)).small())
                            .on_hover_text(format!("{}

{}", event.source, event.message));
                    });
                });
            });
    }

    section(ui, "Host history");
    super::range_picker(app, ui);
    let window = app.window();
    if let Ok(metrics) = app.host.metrics.lock() {
        use egui_plot::{Legend, Line, Plot, PlotPoints};
        Plot::new("host-charts")
            .height(160.0)
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .legend(Legend::default())
            .x_axis_formatter(|mark, _| {
                chrono::DateTime::from_timestamp(mark.value as i64, 0)
                    .map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                    .unwrap_or_default()
            })
            .show(ui, |plot| {
                for (key, label, color) in [
                    ("host_cpu", "host CPU %", green()),
                    ("proc_cpu", "redis process CPU %", amber()),
                ] {
                    let Some(series) = metrics.get(key) else { continue };
                    let points = series.window(window.0, window.1, 1200);
                    if !points.is_empty() {
                        plot.line(Line::new(label, PlotPoints::from(points)).color(color));
                    }
                }
            });
    }
    ui.label(RichText::new(format!("Counters sampled every 2 s. {} disks tracked.", fmt_count(snapshot.disks.len() as f64))).color(dim()).small());
}
