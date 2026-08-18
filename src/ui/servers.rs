//! Server connection manager (spec section 3): the left panel and the editor.

use super::{dot, AMBER, DIM, GREEN, RED};
use crate::app::App;
use crate::config::{AuthMethod, ServerConfig};
use crate::rds::{Cmd, ConnState};
use crate::util::{ago, fmt_count, fmt_duration};
use egui::RichText;

pub fn side_panel(app: &mut App, ctx: &egui::Context) {
    egui::SidePanel::left("servers")
        .default_width(260.0)
        .width_range(220.0..=420.0)
        .show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Redis servers").strong().size(15.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let may_manage = app.role().can_manage_servers();
                    ui.add_enabled_ui(may_manage, |ui| {
                        if ui
                            .button("+")
                            .on_hover_text("Add server")
                            .on_disabled_hover_text(
                                "Adding servers needs the Super Admin role. Change it under Settings.",
                            )
                            .clicked()
                        {
                            app.editor = Some((None, ServerConfig::default(), String::new()));
                        }
                    });
                    if !may_manage {
                        ui.label(RichText::new("Super Admin only").color(DIM).small());
                    }
                });
            });
            ui.separator();

            let mut select: Option<usize> = None;
            let mut edit: Option<usize> = None;
            for (index, handle) in app.servers.iter().enumerate() {
                let (conn, uptime, version, db) = handle
                    .state
                    .lock()
                    .map(|s| {
                        (
                            s.conn.clone(),
                            s.info.int("uptime_in_seconds"),
                            s.info.get("redis_version").unwrap_or("-").to_string(),
                            s.current_db,
                        )
                    })
                    .unwrap_or((ConnState::Disconnected, None, "-".into(), 0));

                let color = match &conn {
                    ConnState::Connected => GREEN,
                    ConnState::Connecting => AMBER,
                    ConnState::Failed(_) => RED,
                    ConnState::Disconnected => DIM,
                };
                let selected = app.selected == Some(index);
                let response = egui::Frame::group(ui.style())
                    .fill(if selected {
                        egui::Color32::from_rgb(34, 38, 46)
                    } else {
                        egui::Color32::from_rgb(24, 27, 32)
                    })
                    .corner_radius(6.0)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            dot(ui, color);
                            ui.label(RichText::new(&handle.cfg.name).strong());
                            if handle.cfg.tls {
                                ui.label(RichText::new("TLS").color(GREEN).small());
                            }
                            if handle.cfg.read_only {
                                ui.label(RichText::new("RO").color(AMBER).small())
                                    .on_hover_text("Read-only: write commands are refused");
                            }
                        });
                        ui.label(RichText::new(handle.cfg.endpoint()).color(DIM).small());
                        ui.label(
                            RichText::new(match &conn {
                                ConnState::Connected => format!(
                                    "v{version} - db{db} - up {}",
                                    uptime.map(fmt_duration).unwrap_or_else(|| "-".into())
                                ),
                                other => other.label(),
                            })
                            .color(if matches!(conn, ConnState::Failed(_)) { RED } else { DIM })
                            .small(),
                        );
                    })
                    .response;

                if response.interact(egui::Sense::click()).clicked() {
                    select = Some(index);
                }
                response.context_menu(|ui| {
                    if ui.button("Edit").clicked() {
                        edit = Some(index);
                        ui.close();
                    }
                });
                ui.add_space(2.0);
            }
            if let Some(index) = select {
                app.selected = Some(index);
            }
            if let Some(index) = edit
                && let Some(cfg) = app.cfg.servers.get(index).cloned() {
                    app.editor = Some((Some(index), cfg, String::new()));
                }

            ui.add_space(8.0);
            actions(app, ui);
        });
}

fn actions(app: &mut App, ui: &mut egui::Ui) {
    let Some(index) = app.selected else { return };
    let Some(handle) = app.servers.get(index) else { return };
    let name = handle.cfg.name.clone();
    let endpoint = handle.cfg.endpoint();
    let (connected, busy, current_db, databases, last_poll, configured_dbs) = handle
        .state
        .lock()
        .map(|s| {
            (
                s.conn.is_connected(),
                s.busy.clone(),
                s.current_db,
                s.databases(),
                s.last_poll,
                s.configured_database_count(),
            )
        })
        .unwrap_or((false, None, 0, Vec::new(), None, None));

    ui.separator();
    ui.label(RichText::new(&name).strong());

    ui.horizontal_wrapped(|ui| {
        if connected {
            if ui.button("Disconnect").clicked() {
                app.send_read(Cmd::Disconnect);
            }
        } else if ui.button("Connect").clicked() {
            app.send_read(Cmd::Connect);
        }
        if ui.button("Test").clicked() {
            app.send_read(Cmd::TestConnection);
        }
    });

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Database").color(DIM));
        let mut db = current_db;
        let current_keys = databases
            .iter()
            .find(|row| row.index == current_db)
            .map(|row| row.keys)
            .unwrap_or(0);
        egui::ComboBox::from_id_salt("db-select")
            .selected_text(format!("db{db} ({} keys)", fmt_count(current_keys as f64)))
            .show_ui(ui, |ui| {
                for row in &databases {
                    let label = if row.keys == 0 {
                        format!("db{} - empty", row.index)
                    } else {
                        format!("db{} - {} keys", row.index, fmt_count(row.keys as f64))
                    };
                    ui.selectable_value(&mut db, row.index, label);
                }
            });
        if db != current_db {
            app.select_db(db);
        }
    });
    if connected {
        let populated = databases.iter().filter(|row| row.keys > 0).count();
        ui.label(
            RichText::new(match configured_dbs {
                Some(count) => format!("{count} databases on server, {populated} holding keys"),
                None => format!(
                    "{} database(s) seen via INFO; CONFIG GET databases is unavailable, so the                      full range is unknown",
                    databases.len()
                ),
            })
            .color(DIM)
            .small(),
        );
    }

    // Live settings mirrored into the worker.
    let mut refresh_ms = app.cfg.servers[index].refresh_ms;
    let mut read_only = app.cfg.servers[index].read_only;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Refresh").color(DIM));
        if ui
            .add(egui::DragValue::new(&mut refresh_ms).range(200..=60_000).suffix(" ms"))
            .changed()
        {
            app.cfg.servers[index].refresh_ms = refresh_ms;
            app.servers[index].sync_settings(&app.cfg.servers[index]);
            app.save();
        }
    });
    if ui
        .checkbox(&mut read_only, "Read-only connection")
        .on_hover_text("When on, every write and destructive command is refused and logged")
        .changed()
    {
        app.cfg.servers[index].read_only = read_only;
        app.servers[index].sync_settings(&app.cfg.servers[index]);
        app.save();
        let entry = crate::audit::AuditEntry::new(&name, "POLICY CHANGED", "read_only")
            .after(read_only.to_string());
        let _ = crate::audit::record(&entry);
        app.reload_audit();
    }

    if let Some(busy) = busy {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(busy).color(AMBER).small());
            if ui.small_button("Cancel").clicked()
                && let Some(handle) = app.servers.get(index) {
                    handle.cancel();
                }
        });
    }
    if let Some(at) = last_poll {
        ui.label(RichText::new(format!("Updated {}", ago(at))).color(DIM).small());
    }

    ui.add_space(8.0);
    ui.label(RichText::new("Destructive").color(RED).small());
    let admin = app.role().can_admin();
    ui.add_enabled_ui(connected && admin && !read_only, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Flush DB").clicked() {
                app.confirm(
                    "Flush database",
                    format!(
                        "This deletes every key in db{current_db} on {name} ({endpoint}). \
                         The data cannot be recovered from Redis afterwards."
                    ),
                    Some(format!("FLUSH db{current_db}")),
                    Cmd::FlushDb { db: current_db },
                );
            }
            if ui.button("Shutdown").clicked() {
                app.confirm(
                    "Shut down Redis",
                    format!(
                        "Sends SHUTDOWN SAVE to {name} ({endpoint}). Redis stops serving \
                         immediately; restarting it is a host-level operation this tool does not perform."
                    ),
                    Some("SHUTDOWN".into()),
                    Cmd::Shutdown { save: true },
                );
            }
        });
    });
    if read_only {
        ui.label(RichText::new("Connection is read-only.").color(DIM).small());
    } else if !admin {
        ui.label(RichText::new("Requires Admin role.").color(DIM).small());
    }

    ui.add_space(8.0);
    if app.role().can_manage_servers() {
        ui.horizontal(|ui| {
            if ui.button("Edit server").clicked()
                && let Some(cfg) = app.cfg.servers.get(index).cloned() {
                    app.editor = Some((Some(index), cfg, String::new()));
                }
            if ui.button(RichText::new("Remove").color(RED)).clicked() {
                app.remove_server(index);
            }
        });
    }
}

pub fn editor_window(app: &mut App, ctx: &egui::Context) {
    let Some((index, mut cfg, mut password)) = app.editor.take() else { return };
    let mut keep_open = true;
    let mut save = false;

    egui::Window::new(if index.is_some() { "Edit server" } else { "Add server" })
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.set_min_width(420.0);
            egui::Grid::new("server-form").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut cfg.name);
                ui.end_row();

                ui.label("Host");
                ui.text_edit_singleline(&mut cfg.host);
                ui.end_row();

                ui.label("Port");
                ui.add(egui::DragValue::new(&mut cfg.port).range(1..=65_535));
                ui.end_row();

                ui.label("Database");
                ui.add(egui::DragValue::new(&mut cfg.db).range(0..=63));
                ui.end_row();

                ui.label("Authentication");
                egui::ComboBox::from_id_salt("auth")
                    .selected_text(cfg.auth.label())
                    .show_ui(ui, |ui| {
                        for method in [AuthMethod::None, AuthMethod::Password, AuthMethod::UserPassword] {
                            ui.selectable_value(&mut cfg.auth, method, method.label());
                        }
                    });
                ui.end_row();

                if cfg.auth == AuthMethod::UserPassword {
                    ui.label("Username");
                    ui.text_edit_singleline(&mut cfg.username);
                    ui.end_row();
                }

                if cfg.auth != AuthMethod::None {
                    ui.label("Password");
                    ui.vertical(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut password).password(true));
                        ui.label(
                            RichText::new(if index.is_some() {
                                "Leave blank to keep the stored password"
                            } else {
                                "Stored in the Windows Credential Manager"
                            })
                            .color(DIM)
                            .small(),
                        );
                    });
                    ui.end_row();
                }

                ui.label("TLS");
                ui.vertical(|ui| {
                    ui.checkbox(&mut cfg.tls, "Enable TLS");
                    if cfg.tls {
                        ui.checkbox(&mut cfg.tls_insecure, "Skip certificate validation");
                        if cfg.tls_insecure {
                            ui.label(
                                RichText::new(
                                    "Certificate validation is off: the connection can be intercepted.",
                                )
                                .color(RED)
                                .small(),
                            );
                        }
                    }
                });
                ui.end_row();

                ui.label("Policy");
                ui.vertical(|ui| {
                    ui.checkbox(&mut cfg.read_only, "Read-only connection");
                    ui.label(
                        RichText::new("Recommended for production instances.").color(DIM).small(),
                    );
                });
                ui.end_row();

                ui.label("Refresh interval");
                ui.add(egui::DragValue::new(&mut cfg.refresh_ms).range(200..=60_000).suffix(" ms"));
                ui.end_row();

                ui.label("SCAN COUNT");
                ui.vertical(|ui| {
                    ui.add(egui::DragValue::new(&mut cfg.scan_count).range(10..=10_000));
                    ui.label(
                        RichText::new("Keys per SCAN call. Higher finishes sooner but holds Redis longer per call.")
                            .color(DIM)
                            .small(),
                    );
                });
                ui.end_row();

                ui.label("Connect timeout");
                ui.add(egui::DragValue::new(&mut cfg.connect_timeout_ms).range(500..=60_000).suffix(" ms"));
                ui.end_row();
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
                    save = true;
                }
                if ui.button("Cancel").clicked() {
                    keep_open = false;
                }
            });
        });

    if save {
        if !password.is_empty()
            && let Err(e) = cfg.store_password(&password) {
                app.toasts.push(crate::rds::Notice::error(format!(
                    "Could not store the password in the credential manager: {e}"
                )));
            }
        if cfg.auth == AuthMethod::None {
            cfg.delete_password();
        }
        match index {
            Some(i) => app.update_server(i, cfg),
            None => app.add_server(cfg),
        }
        // Do not keep the secret in UI memory.
        password.clear();
        return;
    }
    if keep_open {
        app.editor = Some((index, cfg, password));
    }
}
