//! Replication, persistence, configuration and the Windows host view
//! (spec sections 14, 15, 16, 22).

use super::{dot, metric, require_connection, section, AMBER, DIM, GREEN, RED};
use crate::app::App;
use crate::host::HostCmd;
use crate::rds::{config_is_dangerous, config_needs_restart, Cmd, ConfigGroup};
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
        metric(ui, "Role", role.to_uppercase(), Some(info.text("redis_mode").to_string()), GREEN);
        metric(ui, "Replication offset", fmt_count(info.num("master_repl_offset").unwrap_or(0.0)), Some(format!("id {}", ellipsize(info.text("master_replid"), 16))), DIM);
        if role == "master" {
            metric(ui, "Connected replicas", fmt_count(replicas.len() as f64), Some(format!("min-replicas-to-write {}", info.text("min_slaves_to_write"))), GREEN);
        } else {
            let link = info.text("master_link_status").to_string();
            metric(ui, "Master link", link.to_uppercase(), Some(format!("{}:{}", info.text("master_host"), info.text("master_port"))), if link == "up" { GREEN } else { RED });
            metric(ui, "Last IO", format!("{}s ago", info.text("master_last_io_seconds_ago")), Some(format!("sync in progress {}", info.text("master_sync_in_progress"))), DIM);
            metric(ui, "Read-only replica", info.text("slave_read_only").to_string(), Some(format!("priority {}", info.text("slave_priority"))), DIM);
        }
        metric(ui, "Backlog", fmt_bytes(info.num("repl_backlog_size").unwrap_or(0.0)), Some(format!("active {}", info.text("repl_backlog_active"))), DIM);
    });

    if role == "master" {
        section(ui, "Replicas");
        if replicas.is_empty() {
            ui.label(RichText::new("No replicas are attached to this master.").color(DIM));
        }
        for replica in &replicas {
            let lagging = replica.lag_secs >= app.thresholds.replica_lag_secs;
            let online = replica.state == "online";
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    dot(ui, if !online || lagging { RED } else { GREEN });
                    ui.label(RichText::new(format!("{}:{}", replica.ip, replica.port)).strong());
                    ui.label(RichText::new(format!("state {}", replica.state)).color(if online { DIM } else { RED }));
                    ui.label(RichText::new(format!("lag {}s", replica.lag_secs)).color(if lagging { RED } else { DIM }));
                    ui.label(RichText::new(format!("offset {}", fmt_count(replica.offset as f64))).color(DIM));
                    let behind = info.num("master_repl_offset").unwrap_or(0.0) - replica.offset as f64;
                    if behind > 0.0 {
                        ui.label(RichText::new(format!("{} bytes behind", fmt_count(behind))).color(AMBER));
                    }
                });
            });
        }
        section(ui, "Replica lag over time");
        super::range_picker(app, ui);
        let window = app.window();
        let Ok(state) = shared.lock() else { return };
        super::chart(ui, &state, "repl-lag", 140.0, window, &[("replica_lag", "worst replica lag (s)", AMBER)], |v| format!("{v:.0}s"));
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
                    .color(RED),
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
        metric(ui, "RDB", if rdb_ok { "HEALTHY" } else { "FAILING" }.into(), Some(format!("last save {}", fmt_duration(save_age))), if rdb_ok { GREEN } else { RED });
        metric(ui, "AOF", if !aof_enabled { "OFF".into() } else if aof_ok { "HEALTHY".to_string() } else { "FAILING".into() }, Some(format!("rewrite {}", if info.int("aof_rewrite_in_progress").unwrap_or(0) == 1 { "running" } else { "idle" })), if !aof_enabled { AMBER } else if aof_ok { GREEN } else { RED });
        metric(ui, "Changes since save", fmt_count(info.num("rdb_changes_since_last_save").unwrap_or(0.0)), Some(format!("loading {}", info.text("loading"))), DIM);
        metric(ui, "Last save duration", format!("{}s", info.text("rdb_last_bgsave_time_sec")), Some(format!("current {}s", info.text("rdb_current_bgsave_time_sec"))), DIM);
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
                .color(DIM),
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
        ui.label(RichText::new("Connection is read-only.").color(DIM).small());
    } else if !admin {
        ui.label(RichText::new("Requires Admin role.").color(DIM).small());
    }
    ui.label(
        RichText::new(
            "Snapshot files stay on the Redis host; copying them off the machine is outside what \
             this tool does.",
        )
        .color(DIM)
        .small(),
    );
}

// ------------------------------------------------------------------ config

pub fn config_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (entries, unsupported) = {
        let Ok(state) = shared.lock() else { return };
        (state.config.clone(), state.unsupported.clone())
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
        ui.label(RichText::new("Search").color(DIM));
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
        .color(DIM)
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
                let secret = entry.name.contains("pass") || entry.name.contains("auth");
                row.col(|ui| {
                    ui.label(RichText::new(&entry.name).color(GREEN));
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
                    ui.label(RichText::new(entry.group.label()).color(DIM).small());
                });
                row.col(|ui| {
                    if config_needs_restart(&entry.name) {
                        ui.label(RichText::new("restart required").color(AMBER).small());
                    } else if config_is_dangerous(&entry.name) {
                        ui.label(RichText::new("high impact").color(AMBER).small());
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
            ui.label(RichText::new(&name).color(GREEN).strong());
            ui.add(egui::TextEdit::singleline(&mut value).desired_width(f32::INFINITY));
            if config_needs_restart(&name) {
                ui.label(RichText::new("This parameter only takes effect after Redis restarts.").color(AMBER).small());
            }
            if config_is_dangerous(&name) {
                ui.label(
                    RichText::new("High impact: a wrong value here can stop Redis accepting writes or expose it on the network.")
                        .color(RED)
                        .small(),
                );
            }
            ui.label(
                RichText::new("CONFIG SET changes the running server only; the change is recorded in the audit log.")
                    .color(DIM)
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
        metric(ui, "Host", if snapshot.hostname.is_empty() { "-".into() } else { snapshot.hostname.clone() }, Some(snapshot.os.clone()), GREEN);
        metric(ui, "CPU", format!("{:.0}%", snapshot.cpu_percent), Some(format!("{} logical cores", snapshot.cpu_cores)), if snapshot.cpu_percent > 85.0 { AMBER } else { GREEN });
        metric(
            ui,
            "Memory",
            format!("{} / {}", fmt_bytes(snapshot.memory_used as f64), fmt_bytes(snapshot.memory_total as f64)),
            Some(fmt_percent(snapshot.memory_used as f64 / snapshot.memory_total.max(1) as f64)),
            DIM,
        );
        metric(ui, "Network", format!("{}/s in", fmt_bytes(snapshot.net_in_rate)), Some(format!("{}/s out", fmt_bytes(snapshot.net_out_rate))), DIM);
        metric(
            ui,
            "Swap",
            if snapshot.swap_total == 0 {
                "none".to_string()
            } else {
                format!("{} / {}", fmt_bytes(snapshot.swap_used as f64), fmt_bytes(snapshot.swap_total as f64))
            },
            Some("paging file".into()),
            if snapshot.swap_total > 0 && snapshot.swap_used * 4 > snapshot.swap_total { AMBER } else { DIM },
        );
        metric(ui, "Host uptime", fmt_duration(snapshot.uptime_secs as i64), snapshot.updated_at.map(ago), DIM);
    });

    if !local {
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "The selected Redis server is not on this machine. Host and process metrics below \
                 describe the machine running this tool, not the Redis host.",
            )
            .color(AMBER),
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
                .color(DIM),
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
            dot(ui, if running { GREEN } else { RED });
            ui.label(RichText::new(&service.name).strong());
            ui.label(RichText::new(&service.state).color(if running { GREEN } else { RED }));
            ui.label(RichText::new(format!("startup {}", service.start_type)).color(DIM));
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
        ui.label(RichText::new("Provider").color(DIM));
        ui.add(egui::TextEdit::singleline(&mut app.event_source).desired_width(140.0));
        if ui.button("Fetch last 20").clicked() {
            app.host.send(HostCmd::FetchEvents { source: app.event_source.clone(), max: 20 });
        }
        ui.label(RichText::new("Reads the Application log for the given provider.").color(DIM).small());
    });
    if snapshot.events.is_empty() {
        ui.label(RichText::new("No entries loaded.").color(DIM).small());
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
                            "Error" | "Critical" => RED,
                            "Warning" => AMBER,
                            _ => DIM,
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
                    ("host_cpu", "host CPU %", GREEN),
                    ("proc_cpu", "redis process CPU %", AMBER),
                ] {
                    let Some(series) = metrics.get(key) else { continue };
                    let points = series.window(window.0, window.1, 1200);
                    if !points.is_empty() {
                        plot.line(Line::new(label, PlotPoints::from(points)).color(color));
                    }
                }
            });
    }
    ui.label(RichText::new(format!("Counters sampled every 2 s. {} disks tracked.", fmt_count(snapshot.disks.len() as f64))).color(DIM).small());
}
