//! Key browser and key inspector (spec sections 5 and 6).

use super::{require_connection, section, amber, dim, green, red};
use crate::app::App;
use crate::rds::{Cmd, KeySort, KeyType, KeyValue};
use crate::util::{ellipsize, fmt_bytes, fmt_count, fmt_ttl};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::sync::Arc;

const TYPES: [(&str, Option<KeyType>); 8] = [
    ("All", None),
    ("String", Some(KeyType::String)),
    ("Hash", Some(KeyType::Hash)),
    ("List", Some(KeyType::List)),
    ("Set", Some(KeyType::Set)),
    ("ZSet", Some(KeyType::ZSet)),
    ("Stream", Some(KeyType::Stream)),
    ("JSON", Some(KeyType::Json)),
];

pub fn view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };

    toolbar(app, ui);


    let (rows, cursor, done, scanning, scan_ms, db, detail, databases) = {
        let Ok(state) = shared.lock() else { return };
        (
            state.keys.rows.clone(),
            state.keys.cursor,
            state.keys.done,
            state.keys.scanning,
            state.keys.last_scan_ms,
            state.current_db,
            state.key_detail.clone(),
            state.databases(),
        )
    };

    db_strip(app, ui, &databases, db);

    let visible = filter_sort(app, &rows);

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "db{db} - {} loaded, {} shown{}",
                fmt_count(rows.len() as f64),
                fmt_count(visible.len() as f64),
                if done { ", keyspace fully walked" } else { "" }
            ))
            .color(dim()),
        );
        if scan_ms > 0 {
            ui.label(RichText::new(format!("last page {scan_ms} ms")).color(dim()).small());
        }
        if scanning {
            ui.spinner();
        }
    });
    ui.separator();

    let available = ui.available_height();
    ui.horizontal_top(|ui| {
        // --- key list -----------------------------------------------------
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() * 0.46).max(320.0));
            ui.set_height(available);
            table(app, ui, &visible);
            ui.horizontal(|ui| {
                let more = !done;
                ui.add_enabled_ui(more && !scanning, |ui| {
                    if ui.button("Load next page").clicked() {
                        app.send_read(Cmd::ScanKeys {
                            pattern: app.keys_ui.pattern.clone(),
                            cursor,
                            key_type: app.keys_ui.type_filter,
                        });
                    }
                });
                if scanning && ui.button("Cancel scan").clicked()
                    && let Some(handle) = app.current() {
                        handle.cancel();
                    }
            });
        });

        ui.separator();

        // --- inspector ----------------------------------------------------
        ui.vertical(|ui| {
            ui.set_height(available);
            inspector(app, ui, detail);
        });
    });
}

/// Every database on the server, with its key count. Clicking one issues SELECT
/// and clears the current listing.
fn db_strip(app: &mut App, ui: &mut Ui, databases: &[crate::rds::DatabaseRow], current: i64) {
    let mut switch: Option<i64> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Databases").color(dim()));
        for row in databases {
            let label = if row.keys == 0 {
                format!("db{}", row.index)
            } else {
                format!("db{} ({})", row.index, fmt_count(row.keys as f64))
            };
            let text = if row.keys == 0 {
                RichText::new(label).color(dim())
            } else {
                RichText::new(label)
            };
            let response = ui.selectable_label(row.index == current, text).on_hover_text(format!(
                "{} keys, {} with a TTL
average TTL {}",
                fmt_count(row.keys as f64),
                fmt_count(row.expires as f64),
                if row.avg_ttl_ms == 0 {
                    "not reported".to_string()
                } else {
                    fmt_ttl((row.avg_ttl_ms / 1000) as i64)
                }
            ));
            if response.clicked() && row.index != current {
                switch = Some(row.index);
            }
        }
    });
    if let Some(db) = switch {
        app.keys_ui.selected = None;
        app.select_db(db);
        app.send_read(Cmd::ScanKeys {
            pattern: app.keys_ui.pattern.clone(),
            cursor: 0,
            key_type: app.keys_ui.type_filter,
        });
    }
    ui.separator();
}

fn toolbar(app: &mut App, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Pattern").color(dim()));
        let response = ui.add(
            egui::TextEdit::singleline(&mut app.keys_ui.pattern)
                .desired_width(220.0)
                .hint_text("user:*"),
        );
        let submitted = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.button("Scan").clicked() || submitted {
            app.keys_ui.selected = None;
            app.send_read(Cmd::ScanKeys {
                pattern: app.keys_ui.pattern.clone(),
                cursor: 0,
                key_type: app.keys_ui.type_filter,
            });
        }

        egui::ComboBox::from_id_salt("type-filter")
            .selected_text(
                TYPES
                    .iter()
                    .find(|(_, t)| *t == app.keys_ui.type_filter)
                    .map(|(label, _)| *label)
                    .unwrap_or("All"),
            )
            .show_ui(ui, |ui| {
                for (label, value) in TYPES {
                    ui.selectable_value(&mut app.keys_ui.type_filter, value, label);
                }
            });

        ui.label(RichText::new("Contains").color(dim()));
        ui.add(egui::TextEdit::singleline(&mut app.keys_ui.filter_text).desired_width(140.0));

        ui.label(RichText::new("Min size").color(dim()));
        ui.add(egui::DragValue::new(&mut app.keys_ui.min_memory_kb).range(0.0..=1_000_000.0).suffix(" KB"));

        ui.checkbox(&mut app.keys_ui.only_no_ttl, "Only keys without TTL");
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("Sort").color(dim()));
        for (label, sort) in [("Key", KeySort::Key), ("TTL", KeySort::Ttl), ("Memory", KeySort::Memory)] {
            if ui.selectable_label(app.keys_ui.sort == sort, label).clicked() {
                if app.keys_ui.sort == sort {
                    app.keys_ui.sort_desc = !app.keys_ui.sort_desc;
                } else {
                    app.keys_ui.sort = sort;
                    app.keys_ui.sort_desc = sort != KeySort::Key;
                }
            }
        }
        ui.label(RichText::new(if app.keys_ui.sort_desc { "descending" } else { "ascending" }).color(dim()).small());
        ui.label(
            RichText::new("SCAN is used throughout; KEYS is never issued.")
                .color(dim())
                .small(),
        );
    });
}

fn filter_sort(app: &App, rows: &[crate::rds::KeyRow]) -> Vec<crate::rds::KeyRow> {
    let min_bytes = (app.keys_ui.min_memory_kb * 1024.0) as i64;
    let needle = app.keys_ui.filter_text.to_lowercase();
    let mut visible: Vec<_> = rows
        .iter()
        .filter(|row| {
            (needle.is_empty() || row.key.to_lowercase().contains(&needle))
                && (min_bytes == 0 || row.memory_bytes >= min_bytes)
                && (!app.keys_ui.only_no_ttl || row.ttl_secs == -1)
                && app.keys_ui.type_filter.is_none_or(|t| t == row.key_type)
        })
        .cloned()
        .collect();

    // Every column sorts ascending first, then the direction toggle flips it.
    match app.keys_ui.sort {
        KeySort::Key => visible.sort_by(|a, b| a.key.cmp(&b.key)),
        // Keys without a TTL sort last so the shortest-lived keys stay visible.
        KeySort::Ttl => {
            visible.sort_by_key(|row| if row.ttl_secs < 0 { i64::MAX } else { row.ttl_secs })
        }
        KeySort::Memory => visible.sort_by_key(|row| row.memory_bytes),
    }
    if app.keys_ui.sort_desc {
        visible.reverse();
    }
    visible
}

fn table(app: &mut App, ui: &mut Ui, rows: &[crate::rds::KeyRow]) {
    let mut clicked: Option<String> = None;
    let height = (ui.available_height() - 40.0).max(120.0);
    TableBuilder::new(ui)
        .striped(true)
        .max_scroll_height(height)
        .column(Column::remainder().at_least(180.0))
        .column(Column::auto().at_least(64.0))
        .column(Column::auto().at_least(80.0))
        .column(Column::auto().at_least(80.0))
        .header(20.0, |mut header| {
            header.col(|ui| {
                ui.label(RichText::new("Key").strong());
            });
            header.col(|ui| {
                ui.label(RichText::new("Type").strong());
            });
            header.col(|ui| {
                ui.label(RichText::new("TTL").strong());
            });
            header.col(|ui| {
                ui.label(RichText::new("Memory").strong());
            });
        })
        .body(|body| {
            body.rows(18.0, rows.len(), |mut row| {
                let item = &rows[row.index()];
                let selected = app.keys_ui.selected.as_deref() == Some(item.key.as_str());
                row.set_selected(selected);
                row.col(|ui| {
                    if ui
                        .add(egui::Label::new(ellipsize(&item.key, 70)).sense(egui::Sense::click()))
                        .on_hover_text(&item.key)
                        .clicked()
                    {
                        clicked = Some(item.key.clone());
                    }
                });
                row.col(|ui| {
                    ui.label(RichText::new(item.key_type.label()).color(dim()).small());
                });
                row.col(|ui| {
                    let color = match item.ttl_secs {
                        -1 => dim(),
                        secs if secs < 60 => amber(),
                        _ => green(),
                    };
                    ui.label(RichText::new(fmt_ttl(item.ttl_secs)).color(color).small());
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(if item.memory_bytes < 0 {
                            "-".to_string()
                        } else {
                            fmt_bytes(item.memory_bytes as f64)
                        })
                        .small(),
                    );
                });
            });
        });

    if let Some(key) = clicked {
        app.keys_ui.selected = Some(key.clone());
        app.keys_ui.value_page = 0;
        app.keys_ui.editing = false;
        app.keys_ui.rename_input = key.clone();
        app.keys_ui.copy_input = format!("{key}:copy");
        app.send_read(Cmd::InspectKey { key, page: 0 });
    }
}

fn inspector(app: &mut App, ui: &mut Ui, detail: Option<crate::rds::KeyDetail>) {
    let Some(detail) = detail else {
        ui.add_space(20.0);
        ui.label(RichText::new("Select a key to inspect it.").color(dim()));
        return;
    };

    egui::ScrollArea::vertical().id_salt("inspector").show(ui, |ui| {
        ui.label(RichText::new(&detail.key).strong().size(15.0));
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(detail.key_type.label()).color(green()));
            ui.label(RichText::new(format!("db{}", detail.db)).color(dim()));
            ui.label(RichText::new(format!("encoding {}", detail.encoding)).color(dim()));
            ui.label(
                RichText::new(if detail.memory_bytes < 0 {
                    "memory n/a".to_string()
                } else {
                    format!("memory {}", fmt_bytes(detail.memory_bytes as f64))
                })
                .color(dim()),
            );
            ui.label(RichText::new(format!("ttl {}", fmt_ttl(detail.ttl_secs))).color(dim()));
            ui.label(RichText::new(format!("size {}", fmt_count(detail.size as f64))).color(dim()));
        });

        actions(app, ui, &detail);
        ui.separator();

        if detail.truncated {
            ui.label(
                RichText::new("Large value: only the current page was fetched from Redis.")
                    .color(amber())
                    .small(),
            );
        }
        value(app, ui, &detail);
    });
}

fn actions(app: &mut App, ui: &mut Ui, detail: &crate::rds::KeyDetail) {
    let read_only = app
        .selected
        .and_then(|i| app.cfg.servers.get(i))
        .map(|c| c.read_only)
        .unwrap_or(true);
    let operator = app.role().can_operate() && !read_only;
    let admin = app.role().can_admin() && !read_only;
    let key = detail.key.clone();

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button("Copy value").clicked() {
            ui.ctx().copy_text(value_as_text(detail));
        }
        if ui.button("Export JSON").clicked() {
            let dir = crate::config::data_dir().join("exports");
            let _ = std::fs::create_dir_all(&dir);
            let file = dir.join(format!("{}.json", sanitize(&key)));
            app.send_read(Cmd::ExportKey { key: key.clone(), path: file });
        }
        if ui.button("Refresh").clicked() {
            app.send_read(Cmd::InspectKey { key: key.clone(), page: app.keys_ui.value_page });
        }
    });

    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(operator, |ui| {
            ui.label(RichText::new("TTL").color(dim()));
            ui.add(egui::TextEdit::singleline(&mut app.keys_ui.ttl_input).desired_width(70.0));
            if ui.button("Set TTL").clicked()
                && let Ok(secs) = app.keys_ui.ttl_input.trim().parse::<i64>() {
                    app.send(Cmd::SetTtl { key: key.clone(), secs });
                    app.send_read(Cmd::InspectKey { key: key.clone(), page: 0 });
                }
            if ui.button("Remove TTL").clicked() {
                app.send(Cmd::PersistKey { key: key.clone() });
                app.send_read(Cmd::InspectKey { key: key.clone(), page: 0 });
            }
        });
    });

    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(admin, |ui| {
            ui.add(egui::TextEdit::singleline(&mut app.keys_ui.rename_input).desired_width(160.0));
            if ui.button("Rename").clicked() {
                let to = app.keys_ui.rename_input.trim().to_string();
                if !to.is_empty() && to != key {
                    app.confirm(
                        "Rename key",
                        format!("RENAME overwrites {to} if it already exists."),
                        None,
                        Cmd::RenameKey { from: key.clone(), to },
                    );
                }
            }
            ui.add(egui::TextEdit::singleline(&mut app.keys_ui.copy_input).desired_width(160.0));
            if ui.button("Duplicate").clicked() {
                let to = app.keys_ui.copy_input.trim().to_string();
                if !to.is_empty() {
                    app.send(Cmd::CopyKey { from: key.clone(), to });
                }
            }
            if ui.button(RichText::new("Delete").color(red())).clicked() {
                app.confirm(
                    "Delete key",
                    format!(
                        "Deletes {key} ({}, {}) from db{}. This cannot be undone.",
                        detail.key_type.label(),
                        if detail.memory_bytes < 0 {
                            "size unknown".into()
                        } else {
                            fmt_bytes(detail.memory_bytes as f64)
                        },
                        detail.db
                    ),
                    Some("DELETE".into()),
                    Cmd::DeleteKey { key: key.clone() },
                );
            }
        });
    });
    if read_only {
        ui.label(RichText::new("Connection is read-only; edits are refused.").color(dim()).small());
    }
}

fn value(app: &mut App, ui: &mut Ui, detail: &crate::rds::KeyDetail) {
    let key = detail.key.clone();
    let read_only = app
        .selected
        .and_then(|i| app.cfg.servers.get(i))
        .map(|c| c.read_only)
        .unwrap_or(true);
    let admin = app.role().can_admin() && !read_only;

    match &detail.value {
        KeyValue::StringChunk { chunk, offset, total_len, binary } => {
            section(ui, "Value");
            ui.label(
                RichText::new(format!(
                    "bytes {}..{} of {}",
                    offset,
                    offset + chunk.len(),
                    fmt_count(*total_len as f64)
                ))
                .color(dim())
                .small(),
            );
            if *binary {
                ui.label(RichText::new("Value contains binary data; shown lossily as UTF-8.").color(amber()).small());
            }
            if app.keys_ui.editing {
                ui.add(
                    egui::TextEdit::multiline(&mut app.keys_ui.edit_buffer)
                        .desired_rows(12)
                        .desired_width(f32::INFINITY)
                        .code_editor(),
                );
                ui.horizontal(|ui| {
                    if ui.button("Save value").clicked() {
                        app.confirm(
                            "Overwrite value",
                            format!("Replaces the whole value of {key} with the edited text."),
                            None,
                            Cmd::SetStringValue { key: key.clone(), value: app.keys_ui.edit_buffer.clone() },
                        );
                        app.keys_ui.editing = false;
                    }
                    if ui.button("Cancel").clicked() {
                        app.keys_ui.editing = false;
                    }
                });
            } else {
                let mut text = chunk.clone();
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .desired_rows(12)
                        .desired_width(f32::INFINITY)
                        .code_editor()
                        .interactive(false),
                );
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(admin && !detail.truncated && *offset == 0, |ui| {
                        if ui.button("Edit").clicked() {
                            app.keys_ui.edit_buffer = chunk.clone();
                            app.keys_ui.editing = true;
                        }
                    });
                    if detail.truncated {
                        ui.label(RichText::new("Editing is disabled for partially loaded values.").color(dim()).small());
                    }
                });
            }
            pager(app, ui, &key, detail.truncated);
        }
        KeyValue::Pairs { items, cursor } => {
            section(ui, "Fields");
            egui::Grid::new("pairs").num_columns(2).striped(true).show(ui, |ui| {
                for (field, val) in items {
                    ui.label(RichText::new(field).color(green()));
                    ui.label(ellipsize(val, 160));
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| {
                ui.add_enabled_ui(admin, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut app.keys_ui.hash_field).desired_width(120.0).hint_text("field"));
                    ui.add(egui::TextEdit::singleline(&mut app.keys_ui.edit_buffer).desired_width(200.0).hint_text("value"));
                    if ui.button("Set field").clicked() && !app.keys_ui.hash_field.is_empty() {
                        app.send(Cmd::SetHashField {
                            key: key.clone(),
                            field: app.keys_ui.hash_field.clone(),
                            value: app.keys_ui.edit_buffer.clone(),
                        });
                    }
                });
            });
            cursor_pager(app, ui, &key, *cursor);
        }
        KeyValue::ScanItems { items, cursor } => {
            section(ui, "Members");
            egui::Grid::new("scan-items").num_columns(1).striped(true).show(ui, |ui| {
                for item in items {
                    ui.label(ellipsize(item, 180));
                    ui.end_row();
                }
            });
            cursor_pager(app, ui, &key, *cursor);
        }
        KeyValue::Items { items, start } => {
            section(ui, "Elements");
            egui::Grid::new("items").num_columns(2).striped(true).show(ui, |ui| {
                for (offset, item) in items.iter().enumerate() {
                    ui.label(RichText::new(format!("{}", start + offset as i64)).color(dim()));
                    ui.label(ellipsize(item, 180));
                    ui.end_row();
                }
            });
            pager(app, ui, &key, detail.truncated);
        }
        KeyValue::Scored { items, start } => {
            section(ui, "Members");
            egui::Grid::new("scored").num_columns(3).striped(true).show(ui, |ui| {
                for (offset, (member, score)) in items.iter().enumerate() {
                    ui.label(RichText::new(format!("{}", start + offset as i64)).color(dim()));
                    ui.label(ellipsize(member, 140));
                    ui.label(RichText::new(format!("{score}")).color(green()));
                    ui.end_row();
                }
            });
            pager(app, ui, &key, detail.truncated);
        }
        KeyValue::StreamEntries { items } => {
            section(ui, "Entries");
            for (id, fields) in items {
                ui.label(RichText::new(id).color(green()).small());
                egui::Grid::new(format!("stream-{id}")).num_columns(2).show(ui, |ui| {
                    for (field, val) in fields {
                        ui.label(RichText::new(field).color(dim()));
                        ui.label(ellipsize(val, 160));
                        ui.end_row();
                    }
                });
                ui.separator();
            }
        }
        KeyValue::Unsupported(message) => {
            ui.label(RichText::new(message).color(amber()));
        }
    }
}

/// Paging for HSCAN/SSCAN results. The server's cursor is opaque, so there is no
/// previous page - only the next chunk or a restart from the beginning.
fn cursor_pager(app: &mut App, ui: &mut Ui, key: &str, cursor: u64) {
    ui.horizontal(|ui| {
        ui.add_enabled_ui(cursor != 0, |ui| {
            if ui.button("Next chunk").clicked() {
                app.keys_ui.value_page = cursor as usize;
                app.send_read(Cmd::InspectKey { key: key.to_string(), page: cursor as usize });
            }
        });
        ui.add_enabled_ui(app.keys_ui.value_page != 0, |ui| {
            if ui.button("Back to start").clicked() {
                app.keys_ui.value_page = 0;
                app.send_read(Cmd::InspectKey { key: key.to_string(), page: 0 });
            }
        });
        ui.label(
            RichText::new(if cursor == 0 {
                "end of collection".to_string()
            } else {
                format!("cursor {cursor}")
            })
            .color(dim())
            .small(),
        );
    });
}

fn pager(app: &mut App, ui: &mut Ui, key: &str, has_more: bool) {
    ui.horizontal(|ui| {
        ui.add_enabled_ui(app.keys_ui.value_page > 0, |ui| {
            if ui.button("Previous").clicked() {
                app.keys_ui.value_page = app.keys_ui.value_page.saturating_sub(1);
                app.send_read(Cmd::InspectKey { key: key.to_string(), page: app.keys_ui.value_page });
            }
        });
        ui.label(RichText::new(format!("page {}", app.keys_ui.value_page + 1)).color(dim()).small());
        ui.add_enabled_ui(has_more, |ui| {
            if ui.button("Next").clicked() {
                app.keys_ui.value_page += 1;
                app.send_read(Cmd::InspectKey { key: key.to_string(), page: app.keys_ui.value_page });
            }
        });
    });
}

fn value_as_text(detail: &crate::rds::KeyDetail) -> String {
    match &detail.value {
        KeyValue::StringChunk { chunk, .. } => chunk.clone(),
        KeyValue::Pairs { items, .. } => {
            items.iter().map(|(k, v)| format!("{k}\t{v}")).collect::<Vec<_>>().join("\n")
        }
        KeyValue::Items { items, .. } | KeyValue::ScanItems { items, .. } => items.join("\n"),
        KeyValue::Scored { items, .. } => {
            items.iter().map(|(m, s)| format!("{s}\t{m}")).collect::<Vec<_>>().join("\n")
        }
        KeyValue::StreamEntries { items } => items
            .iter()
            .map(|(id, fields)| {
                let body = fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
                format!("{id} {body}")
            })
            .collect::<Vec<_>>()
            .join("\n"),
        KeyValue::Unsupported(message) => message.clone(),
    }
}

/// Makes a key safe to use as a file name for exports.
fn sanitize(key: &str) -> String {
    key.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>()
        .chars()
        .take(80)
        .collect()
}
