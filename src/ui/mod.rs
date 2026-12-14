//! egui views. Every panel reads a snapshot of worker state and never blocks.

pub mod advisor;
pub mod analysis;
pub mod audit;
pub mod dashboard;
pub mod infra;
pub mod keys;
pub mod monitor;
pub mod servers;

use crate::app::{App, Tab};
use crate::metrics::TimeRange;
use crate::rds::{NoticeLevel, ServerState};
use egui::{Color32, RichText, Ui};
use std::sync::atomic::{AtomicBool, Ordering};

// ------------------------------------------------------------- palette
//
// Semantic colours depend on the active theme. Some helpers (health(),
// severity_color()) have no `Ui` at hand, so the frame loop mirrors the theme
// into this flag once per frame via `sync_theme`.

static DARK: AtomicBool = AtomicBool::new(true);

/// Records whether the dark theme is active. Call at the start of every frame.
pub fn sync_theme(ctx: &egui::Context) {
    DARK.store(ctx.style().visuals.dark_mode, Ordering::Relaxed);
}

fn pick(dark: Color32, light: Color32) -> Color32 {
    if DARK.load(Ordering::Relaxed) { dark } else { light }
}

pub fn green() -> Color32 {
    pick(Color32::from_rgb(80, 200, 120), Color32::from_rgb(22, 128, 60))
}

pub fn amber() -> Color32 {
    pick(Color32::from_rgb(230, 170, 60), Color32::from_rgb(166, 98, 0))
}

pub fn red() -> Color32 {
    pick(Color32::from_rgb(224, 90, 80), Color32::from_rgb(192, 40, 40))
}

pub fn dim() -> Color32 {
    pick(Color32::from_rgb(150, 155, 165), Color32::from_rgb(96, 102, 112))
}

/// Background of metric tiles.
pub fn tile_fill() -> Color32 {
    pick(Color32::from_rgb(26, 29, 35), Color32::WHITE)
}

/// Background of a server card in the side panel.
pub fn card_fill(selected: bool) -> Color32 {
    match (DARK.load(Ordering::Relaxed), selected) {
        (true, true) => Color32::from_rgb(34, 38, 46),
        (true, false) => Color32::from_rgb(24, 27, 32),
        (false, true) => Color32::from_rgb(220, 229, 242),
        (false, false) => Color32::WHITE,
    }
}

/// Background of warning banners.
pub fn warn_fill() -> Color32 {
    pick(Color32::from_rgb(48, 40, 22), Color32::from_rgb(253, 243, 220))
}

/// Background of danger / risk banners.
pub fn danger_fill() -> Color32 {
    pick(Color32::from_rgb(48, 28, 26), Color32::from_rgb(253, 228, 226))
}

pub fn top_bar(app: &mut App, ctx: &egui::Context) {
    egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
        ui.horizontal_wrapped(|ui| {
            for tab in Tab::ALL {
                let selected = app.tab == tab;
                if ui.selectable_label(selected, tab.label()).clicked() {
                    app.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    app.show_settings = true;
                }
                ui.label(RichText::new(format!("Role: {}", app.role().label())).color(dim()));
            });
        });
        ui.add_space(2.0);
    });
}

pub fn central(app: &mut App, ctx: &egui::Context) {
    egui::CentralPanel::default().show(ctx, |ui| {
        if app.selected.is_none() {
            ui.vertical_centered(|ui| {
                ui.add_space(80.0);
                ui.heading("No Redis server configured");
                ui.label(RichText::new("Add a connection to begin.").color(dim()));
                ui.add_space(10.0);
                if app.role().can_manage_servers() {
                    if ui.button("Add server").clicked() {
                        app.editor = Some((
                            None,
                            crate::config::ServerConfig::default(),
                            String::new(),
                        ));
                    }
                } else {
                    ui.label(
                        RichText::new(format!(
                            "Role {} may not manage server connections. Switch to Super Admin under Settings.",
                            app.role().label()
                        ))
                        .color(amber()),
                    );
                    if ui.button("Open settings").clicked() {
                        app.show_settings = true;
                    }
                }
            });
            return;
        }
        match app.tab {
            Tab::Dashboard => dashboard::view(app, ui),
            Tab::Keys => keys::view(app, ui),
            Tab::Ttl => analysis::ttl_view(app, ui),
            Tab::Memory => analysis::memory_view(app, ui),
            Tab::Slowlog => monitor::slowlog_view(app, ui),
            Tab::Commands => monitor::commands_view(app, ui),
            Tab::Clients => monitor::clients_view(app, ui),
            Tab::PubSub => monitor::pubsub_view(app, ui),
            Tab::Streams => monitor::streams_view(app, ui),
            Tab::Replication => infra::replication_view(app, ui),
            Tab::Persistence => infra::persistence_view(app, ui),
            Tab::Config => infra::config_view(app, ui),
            Tab::Host => infra::host_view(app, ui),
            Tab::Advisor => advisor::view(app, ui),
            Tab::Audit => audit::view(app, ui),
        }
    });
}

/// Non-blocking notices from the workers, newest at the bottom.
pub fn toasts(app: &mut App, ctx: &egui::Context) {
    if app.toasts.is_empty() {
        return;
    }
    let recent: Vec<_> = app.toasts.iter().rev().take(4).cloned().collect();
    egui::Area::new("toasts".into())
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(460.0);
                for notice in recent.iter().rev() {
                    let color = match notice.level {
                        NoticeLevel::Info => green(),
                        NoticeLevel::Error => red(),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(notice.at.format("%H:%M:%S").to_string()).color(dim()).small());
                        ui.label(RichText::new(&notice.message).color(color));
                    });
                }
                ui.separator();
                if ui.small_button("Dismiss").clicked() {
                    app.toasts.clear();
                }
            });
        });
}

/// Renders the pending destructive-action dialog, if any.
pub fn confirm_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(confirm) = app.confirm.as_mut() else { return };
    let mut close = false;
    let mut execute = false;

    egui::Modal::new(egui::Id::new("confirm-modal")).show(ctx, |ui| {
        ui.set_max_width(520.0);
        ui.heading(RichText::new(&confirm.title).color(red()));
        ui.add_space(6.0);
        ui.label(&confirm.body);
        ui.add_space(8.0);

        let mut armed = true;
        if let Some(phrase) = &confirm.phrase {
            ui.label(RichText::new(format!("Type {phrase} to confirm:")).color(amber()));
            ui.text_edit_singleline(&mut confirm.typed);
            armed = confirm.typed.trim() == phrase;
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                close = true;
            }
            ui.add_enabled_ui(armed, |ui| {
                if ui.button(RichText::new("Confirm").color(red())).clicked() {
                    execute = true;
                    close = true;
                }
            });
        });
    });

    if execute {
        if let Some(confirm) = app.confirm.take() {
            let role = app.cfg.role;
            if let Some(handle) = app.servers.get(confirm.server) {
                handle.send(confirm.cmd, role);
            }
        }
    } else if close {
        app.confirm = None;
    }
}

pub fn settings_window(app: &mut App, ctx: &egui::Context) {
    if !app.show_settings {
        return;
    }
    let mut open = true;
    egui::Window::new("Settings")
        .open(&mut open)
        .resizable(false)
        .show(ctx, |ui| {
            ui.label(RichText::new("Role").strong());
            ui.label(
                RichText::new(
                    "Local guard rail: limits which actions this installation may perform and is \
                     recorded in the audit log.",
                )
                .color(dim())
                .small(),
            );
            let mut role = app.cfg.role;
            egui::ComboBox::from_id_salt("role")
                .selected_text(role.label())
                .show_ui(ui, |ui| {
                    for option in crate::config::Role::ALL {
                        ui.selectable_value(&mut role, option, option.label());
                    }
                });
            if role != app.cfg.role {
                let entry = crate::audit::AuditEntry::new("-", "USER PERMISSION CHANGED", "role")
                    .before(app.cfg.role.label())
                    .after(role.label());
                let _ = crate::audit::record(&entry);
                app.cfg.role = role;
                app.save();
                app.reload_audit();
            }

            ui.separator();
            ui.label(RichText::new("Theme").strong());
            let mut theme = app.cfg.theme;
            egui::ComboBox::from_id_salt("theme")
                .selected_text(theme.label())
                .show_ui(ui, |ui| {
                    for option in crate::config::ThemeChoice::ALL {
                        ui.selectable_value(&mut theme, option, option.label());
                    }
                });
            if theme != app.cfg.theme {
                app.cfg.theme = theme;
                ctx.set_theme(theme.preference());
                app.save();
            }

            ui.separator();
            ui.label(RichText::new("Advisor thresholds").strong());
            egui::Grid::new("thresholds").num_columns(2).show(ui, |ui| {
                ui.label("Memory warn / critical");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut app.thresholds.memory_warn).speed(0.01).range(0.1..=1.0));
                    ui.add(egui::DragValue::new(&mut app.thresholds.memory_critical).speed(0.01).range(0.1..=1.0));
                });
                ui.end_row();
                ui.label("Hit rate warn (%)");
                ui.add(egui::DragValue::new(&mut app.thresholds.hit_rate_warn).range(0.0..=100.0));
                ui.end_row();
                ui.label("Fragmentation warn");
                ui.add(egui::DragValue::new(&mut app.thresholds.fragmentation_warn).speed(0.05).range(1.0..=10.0));
                ui.end_row();
                ui.label("Slow command (ms)");
                ui.add(egui::DragValue::new(&mut app.thresholds.slow_ms).range(0.1..=10_000.0));
                ui.end_row();
                ui.label("Large key (MB)");
                let mut mb = app.thresholds.large_key_bytes as f64 / (1024.0 * 1024.0);
                if ui.add(egui::DragValue::new(&mut mb).range(0.1..=10_000.0)).changed() {
                    app.thresholds.large_key_bytes = (mb * 1024.0 * 1024.0) as i64;
                }
                ui.end_row();
                ui.label("Replica lag (s)");
                ui.add(egui::DragValue::new(&mut app.thresholds.replica_lag_secs).range(0..=3600));
                ui.end_row();
            });

            ui.separator();
            ui.label(RichText::new("Storage").strong());
            ui.label(RichText::new(format!("Config: {}", crate::config::config_path().display())).color(dim()).small());
            ui.label(RichText::new(format!("Audit log: {}", crate::audit::log_path().display())).color(dim()).small());
            ui.label(
                RichText::new("Redis passwords are stored in the Windows Credential Manager, never in config.json.")
                    .color(dim())
                    .small(),
            );
        });
    app.show_settings = open;
}

// ------------------------------------------------------------- widgets

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
}

/// Compact metric tile used across the dashboard.
pub fn metric(ui: &mut Ui, label: &str, value: String, sub: Option<String>, color: Color32) {
    egui::Frame::group(ui.style())
        .fill(tile_fill())
        .corner_radius(6.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.set_min_width(150.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(label).color(dim()).small());
                ui.label(RichText::new(value).color(color).size(19.0).strong());
                if let Some(sub) = sub {
                    ui.label(RichText::new(sub).color(dim()).small());
                }
            });
        });
}

pub fn kv(ui: &mut Ui, key: &str, value: impl Into<String>) {
    ui.label(RichText::new(key).color(dim()));
    ui.label(value.into());
    ui.end_row();
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).strong().size(15.0));
    ui.separator();
}

pub fn severity_color(ratio: f64, warn: f64, critical: f64) -> Color32 {
    if ratio >= critical {
        red()
    } else if ratio >= warn {
        amber()
    } else {
        green()
    }
}

/// Time-range selector shared by the chart views.
pub fn range_picker(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Range").color(dim()));
        for range in TimeRange::ALL {
            if ui.selectable_label(app.range == range, range.label()).clicked() {
                app.range = range;
            }
        }
        if app.range == TimeRange::Custom {
            ui.add(
                egui::DragValue::new(&mut app.custom_range_mins)
                    .range(1.0..=20_160.0)
                    .suffix(" min"),
            );
        }
    });
}

/// Draws one or more named series from the server metric store.
pub fn chart(
    ui: &mut Ui,
    state: &ServerState,
    id: &str,
    height: f32,
    window: (f64, f64),
    series: &[(&str, &str, Color32)],
    fmt: fn(f64) -> String,
) {
    use egui_plot::{Legend, Line, Plot, PlotPoints};
    let (from, to) = window;
    Plot::new(id)
        .height(height)
        .allow_scroll(false)
        .allow_drag(false)
        .allow_zoom(false)
        .legend(Legend::default())
        .x_axis_formatter(move |mark, _| {
            chrono::DateTime::from_timestamp(mark.value as i64, 0)
                .map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                .unwrap_or_default()
        })
        .y_axis_formatter(move |mark, _| fmt(mark.value))
        .label_formatter(move |name, point| {
            let time = chrono::DateTime::from_timestamp(point.x as i64, 0)
                .map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
                .unwrap_or_default();
            format!("{name}\n{time}\n{}", fmt(point.y))
        })
        .show(ui, |plot| {
            for (key, label, color) in series {
                let Some(values) = state.metrics.get(key) else { continue };
                let points: Vec<[f64; 2]> = values.window(from, to, 1500);
                if points.is_empty() {
                    continue;
                }
                plot.line(Line::new(*label, PlotPoints::from(points)).color(*color).width(1.6_f32));
            }
        });
}

/// Explains a view that cannot be filled because the server refuses the command
/// behind it. Returns true when the command is unavailable.
pub fn unsupported_banner(
    ui: &mut Ui,
    unsupported: &std::collections::BTreeMap<String, String>,
    command: &str,
    consequence: &str,
) -> bool {
    let Some(reason) = unsupported.get(command) else { return false };
    egui::Frame::group(ui.style())
        .fill(warn_fill())
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("{command} is not available on this server")).color(amber()).strong());
            ui.label(RichText::new(reason).color(dim()).small());
            ui.label(consequence);
            ui.label(
                RichText::new(
                    "Managed Redis services (ElastiCache, Azure Cache, Upstash and similar) and                      hosts using rename-command routinely remove these administrative commands.                      Reconnect to retry.",
                )
                .color(dim())
                .small(),
            );
        });
    ui.add_space(6.0);
    true
}

/// "not connected" placeholder shared by the views.
pub fn require_connection(app: &App, ui: &mut Ui) -> bool {
    let connected = app
        .current()
        .and_then(|h| h.state.lock().ok().map(|s| s.conn.is_connected()))
        .unwrap_or(false);
    if !connected {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Not connected").color(amber()).size(16.0));
            ui.label(RichText::new("Use Connect in the server panel.").color(dim()));
        });
    }
    connected
}
