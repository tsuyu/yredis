//! Slowlog, command stats, clients, pub/sub and streams
//! (spec sections 9 through 13).

use super::{metric, require_connection, section, amber, dim, green, red};
use crate::app::App;
use crate::rds::Cmd;
use crate::util::{ellipsize, fmt_bytes, fmt_count, fmt_duration, fmt_ms, fmt_percent, fmt_rate, fmt_unix};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::collections::HashMap;
use std::sync::Arc;

// ----------------------------------------------------------------- slowlog

pub fn slowlog_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (entries, info, unsupported) = {
        let Ok(state) = shared.lock() else { return };
        (state.slowlog.clone(), state.info.clone(), state.unsupported.clone())
    };

    if super::unsupported_banner(
        ui,
        &unsupported,
        "SLOWLOG GET",
        "Slow command history cannot be read. Use the Commands tab: average latency per command          still comes from INFO commandstats.",
    ) {
        return;
    }

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Threshold").color(dim()));
        for value in [1.0, 10.0, 100.0] {
            if ui.selectable_label((app.slow_threshold_ms - value).abs() < f64::EPSILON, format!("{value:.0} ms")).clicked() {
                app.slow_threshold_ms = value;
            }
        }
        ui.add(egui::DragValue::new(&mut app.slow_threshold_ms).range(0.1..=60_000.0).suffix(" ms"));
        if ui.button("Refresh").clicked() {
            app.send_read(Cmd::LoadSlowlog { count: 256 });
        }
        let admin = app.role().can_admin();
        ui.add_enabled_ui(admin, |ui| {
            if ui.button("Reset slowlog").clicked() {
                app.confirm(
                    "Reset slowlog",
                    "Clears the slowlog on the server. Recorded entries are lost for every other tool watching this instance.".into(),
                    None,
                    Cmd::SlowlogReset,
                );
            }
        });
    });
    ui.label(
        RichText::new(format!(
            "Server records commands slower than {} us (slowlog-log-slower-than), keeping {} entries (slowlog-max-len).",
            info.text("slowlog_log_slower_than"),
            info.text("slowlog_max_len")
        ))
        .color(dim())
        .small(),
    );

    let filtered: Vec<_> = entries.iter().filter(|e| e.duration_ms() >= app.slow_threshold_ms).collect();

    // Frequency by command, so a repeated offender stands out from a one-off.
    let mut frequency: HashMap<&str, (u32, f64)> = HashMap::new();
    for entry in &filtered {
        let slot = frequency.entry(entry.command.as_str()).or_insert((0, 0.0));
        slot.0 += 1;
        slot.1 = slot.1.max(entry.duration_ms());
    }
    let mut ranked: Vec<_> = frequency.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));

    section(ui, "Slow commands by worst duration");
    egui::Grid::new("slow-summary").num_columns(3).striped(true).show(ui, |ui| {
        ui.label(RichText::new("Command").strong());
        ui.label(RichText::new("Worst").strong());
        ui.label(RichText::new("Occurrences").strong());
        ui.end_row();
        for (command, (count, worst)) in ranked.iter().take(12) {
            ui.label(*command);
            ui.label(RichText::new(fmt_ms(*worst)).color(if *worst >= app.slow_threshold_ms * 10.0 { red() } else { amber() }));
            ui.label(fmt_count(*count as f64));
            ui.end_row();
        }
    });

    section(ui, &format!("Entries over {:.0} ms ({} of {})", app.slow_threshold_ms, filtered.len(), entries.len()));
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("slowlog")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::auto().at_least(150.0))
        .column(Column::auto().at_least(80.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::remainder().at_least(220.0))
        .column(Column::auto().at_least(140.0))
        .header(20.0, |mut header| {
            for label in ["Timestamp", "Duration", "Command", "Arguments", "Client"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, filtered.len(), |mut row| {
                let entry = filtered[row.index()];
                row.col(|ui| {
                    ui.label(RichText::new(fmt_unix(entry.timestamp)).small())
                        .on_hover_text(format!("slowlog entry id {}", entry.id));
                });
                row.col(|ui| {
                    let color = if entry.duration_ms() >= app.slow_threshold_ms * 10.0 { red() } else { amber() };
                    ui.label(RichText::new(fmt_ms(entry.duration_ms())).color(color));
                });
                row.col(|ui| {
                    ui.label(RichText::new(&entry.command).color(green()));
                });
                row.col(|ui| {
                    ui.label(RichText::new(ellipsize(&entry.args, 90)).small()).on_hover_text(&entry.args);
                });
                row.col(|ui| {
                    let who = if entry.client_name.is_empty() {
                        entry.client_addr.clone()
                    } else {
                        format!("{} ({})", entry.client_addr, entry.client_name)
                    };
                    ui.label(RichText::new(ellipsize(&who, 30)).color(dim()).small());
                });
            });
        });
}

// ---------------------------------------------------------------- commands

pub fn commands_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (info, ops) = {
        let Ok(state) = shared.lock() else { return };
        (state.info.clone(), state.metrics.last("ops").unwrap_or(0.0))
    };

    ui.horizontal_wrapped(|ui| {
        metric(ui, "Commands/sec", fmt_rate(ops), Some(format!("{} total", fmt_count(info.num("total_commands_processed").unwrap_or(0.0)))), green());
        metric(ui, "Errors", fmt_count(info.num("total_error_replies").unwrap_or(0.0)), Some(format!("{} rejected", fmt_count(info.num("rejected_connections").unwrap_or(0.0)))), if info.num("total_error_replies").unwrap_or(0.0) > 0.0 { amber() } else { green() });
        metric(ui, "Keyspace notifications", info.text("notify_keyspace_events").to_string(), None, dim());
        metric(ui, "Distinct commands", fmt_count(info.commandstats.len() as f64), Some("from INFO commandstats".into()), dim());
    });
    ui.label(
        RichText::new(
            "Rates come from INFO commandstats deltas. MONITOR is intentionally not used: it \
             streams every command and adds load to the server.",
        )
        .color(dim())
        .small(),
    );

    section(ui, "Command workload");
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("commandstats")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::auto().at_least(150.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(110.0))
        .column(Column::auto().at_least(100.0))
        .column(Column::auto().at_least(100.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::remainder().at_least(120.0))
        .header(20.0, |mut header| {
            for label in ["Command", "Calls/sec", "Total calls", "Total time", "Avg latency", "Errors", "Share"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, info.commandstats.len(), |mut row| {
                let stat = &info.commandstats[row.index()];
                row.col(|ui| {
                    ui.label(RichText::new(&stat.command).color(green()));
                });
                row.col(|ui| {
                    ui.label(fmt_rate(stat.rate));
                });
                row.col(|ui| {
                    ui.label(fmt_count(stat.calls as f64));
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt_ms(stat.usec as f64 / 1000.0)).color(dim()));
                });
                row.col(|ui| {
                    let ms = stat.usec_per_call / 1000.0;
                    ui.label(RichText::new(fmt_ms(ms)).color(if ms >= app.slow_threshold_ms { amber() } else { dim() }));
                });
                row.col(|ui| {
                    let errors = stat.failed + stat.rejected;
                    ui.label(RichText::new(fmt_count(errors as f64)).color(if errors > 0 { amber() } else { dim() }));
                });
                row.col(|ui| {
                    ui.add(egui::ProgressBar::new(stat.share as f32).text(fmt_percent(stat.share)).desired_height(12.0));
                });
            });
        });
}

// ----------------------------------------------------------------- clients

pub fn clients_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (clients, info, unsupported) = {
        let Ok(state) = shared.lock() else { return };
        (state.clients.clone(), state.info.clone(), state.unsupported.clone())
    };

    if super::unsupported_banner(
        ui,
        &unsupported,
        "CLIENT LIST",
        "Per-connection detail is unavailable. The connection counts below still come from INFO.",
    ) {
        ui.horizontal_wrapped(|ui| {
            metric(ui, "Connected", info.text("connected_clients").to_string(), Some(format!("maxclients {}", info.text("maxclients"))), green());
            metric(ui, "Blocked", info.text("blocked_clients").to_string(), None, dim());
            metric(ui, "Total connections", fmt_count(info.num("total_connections_received").unwrap_or(0.0)), Some(format!("{} rejected", fmt_count(info.num("rejected_connections").unwrap_or(0.0)))), dim());
        });
        return;
    }

    let idle_threshold = app.thresholds.idle_client_secs;
    let buffer_threshold = app.thresholds.client_buffer_bytes;
    let idle_count = clients.iter().filter(|c| c.idle_secs >= idle_threshold).count();
    let fat_count = clients.iter().filter(|c| c.output_buffer >= buffer_threshold).count();

    ui.horizontal_wrapped(|ui| {
        metric(ui, "Connected", fmt_count(clients.len() as f64), Some(format!("maxclients {}", info.text("maxclients"))), green());
        metric(ui, "Blocked", info.text("blocked_clients").to_string(), Some("waiting in BLPOP/XREAD/WAIT".into()), if info.num("blocked_clients").unwrap_or(0.0) > 0.0 { amber() } else { green() });
        metric(ui, "Idle over threshold", fmt_count(idle_count as f64), Some(format!("idle > {}", fmt_duration(idle_threshold))), if idle_count > 10 { amber() } else { dim() });
        metric(ui, "Large output buffers", fmt_count(fat_count as f64), Some(format!("over {}", fmt_bytes(buffer_threshold as f64))), if fat_count > 0 { amber() } else { dim() });
        metric(ui, "Total connections", fmt_count(info.num("total_connections_received").unwrap_or(0.0)), Some(format!("{} rejected", fmt_count(info.num("rejected_connections").unwrap_or(0.0)))), dim());
    });

    ui.horizontal(|ui| {
        if ui.button("Refresh").clicked() {
            app.send_read(Cmd::LoadClients);
        }
        ui.label(RichText::new("CLIENT LIST is polled every few seconds.").color(dim()).small());
    });

    section(ui, "Connected clients");
    let mut sorted = clients;
    sorted.sort_by(|a, b| b.output_buffer.cmp(&a.output_buffer).then(b.age_secs.cmp(&a.age_secs)));
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("clients")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::auto().at_least(60.0))
        .column(Column::auto().at_least(130.0))
        .column(Column::auto().at_least(110.0))
        .column(Column::auto().at_least(50.0))
        .column(Column::auto().at_least(80.0))
        .column(Column::auto().at_least(80.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(60.0))
        .column(Column::remainder().at_least(110.0))
        .header(20.0, |mut header| {
            for label in ["ID", "Address", "Name", "DB", "Age", "Idle", "Input buf", "Output buf", "Flags", "Last command"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, sorted.len(), |mut row| {
                let client = &sorted[row.index()];
                row.col(|ui| {
                    ui.label(RichText::new(client.id.to_string()).color(dim()).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&client.addr).small()).on_hover_text(format!(
                        "ip {}
RESP{}
subscriptions {} channels / {} patterns
MULTI queue {}",
                        client.ip(),
                        client.resp,
                        client.sub,
                        client.psub,
                        if client.multi < 0 { "none".to_string() } else { client.multi.to_string() }
                    ));
                });
                row.col(|ui| {
                    ui.label(RichText::new(if client.name.is_empty() { "-" } else { &client.name }).small());
                });
                row.col(|ui| {
                    ui.label(format!("{}", client.db));
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt_duration(client.age_secs)).small());
                });
                row.col(|ui| {
                    let color = if client.idle_secs >= idle_threshold { amber() } else { dim() };
                    ui.label(RichText::new(fmt_duration(client.idle_secs)).color(color).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt_bytes(client.input_buffer as f64)).small());
                });
                row.col(|ui| {
                    let color = if client.output_buffer >= buffer_threshold { red() } else { dim() };
                    ui.label(RichText::new(fmt_bytes(client.output_buffer as f64)).color(color).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&client.flags).color(dim()).small()).on_hover_text(
                        "N normal, M master, S replica, O monitor, x in MULTI, b blocked",
                    );
                });
                row.col(|ui| {
                    ui.label(RichText::new(&client.cmd).color(green()).small());
                });
            });
        });
}

// ------------------------------------------------------------------ pubsub

pub fn pubsub_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (channels, patterns, info, unsupported) = {
        let Ok(state) = shared.lock() else { return };
        (state.pubsub.clone(), state.pubsub_patterns, state.info.clone(), state.unsupported.clone())
    };

    if super::unsupported_banner(
        ui,
        &unsupported,
        "PUBSUB",
        "Channel and subscriber listing is unavailable on this server.",
    ) {
        return;
    }

    ui.horizontal_wrapped(|ui| {
        metric(ui, "Channels", fmt_count(channels.len() as f64), Some("with at least one subscriber".into()), green());
        metric(ui, "Pattern subscriptions", fmt_count(patterns as f64), Some("PUBSUB NUMPAT".into()), dim());
        metric(ui, "Subscribers total", fmt_count(channels.iter().map(|c| c.subscribers).sum::<i64>() as f64), None, dim());
        metric(ui, "Cluster bus messages", info.text("total_reads_processed").to_string(), Some("reads processed".into()), dim());
    });
    ui.horizontal(|ui| {
        if ui.button("Refresh").clicked() {
            app.send_read(Cmd::LoadPubSub);
        }
        ui.label(
            RichText::new("Channel list comes from PUBSUB CHANNELS/NUMSUB; no subscription is opened by this tool.")
                .color(dim())
                .small(),
        );
    });

    section(ui, "Channels");
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("pubsub")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::remainder().at_least(260.0))
        .column(Column::auto().at_least(120.0))
        .header(20.0, |mut header| {
            for label in ["Channel", "Subscribers"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, channels.len(), |mut row| {
                let channel = &channels[row.index()];
                row.col(|ui| {
                    ui.label(ellipsize(&channel.name, 90));
                });
                row.col(|ui| {
                    ui.label(fmt_count(channel.subscribers as f64));
                });
            });
        });
}

// ----------------------------------------------------------------- streams

pub fn streams_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let stream = {
        let Ok(state) = shared.lock() else { return };
        state.stream.clone()
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new("Stream key").color(dim()));
        ui.add(egui::TextEdit::singleline(&mut app.stream_key).desired_width(240.0).hint_text("orders"));
        if ui.button("Inspect").clicked() && !app.stream_key.trim().is_empty() {
            let key = app.stream_key.trim().to_string();
            app.send_read(Cmd::LoadStreamInfo { key: key.clone() });
            app.send_read(Cmd::InspectKey { key, page: 0 });
        }
        if ui.button("Find streams").clicked() {
            app.keys_ui.pattern = "*".into();
            app.keys_ui.type_filter = Some(crate::rds::KeyType::Stream);
            app.tab = crate::app::Tab::Keys;
            app.send_read(Cmd::ScanKeys {
                pattern: "*".into(),
                cursor: 0,
                key_type: Some(crate::rds::KeyType::Stream),
            });
        }
    });

    let Some(stream) = stream else {
        ui.add_space(10.0);
        ui.label(RichText::new("Enter a stream key to inspect its consumer groups.").color(dim()));
        return;
    };

    ui.horizontal_wrapped(|ui| {
        metric(ui, "Length", fmt_count(stream.length as f64), Some(stream.key.clone()), green());
        metric(ui, "Last id", stream.last_id.clone(), Some(format!("first {}", stream.first_id)), dim());
        metric(ui, "Consumer groups", fmt_count(stream.groups.len() as f64), None, dim());
    });

    section(ui, "Consumer groups");
    egui::Grid::new("stream-groups").num_columns(5).striped(true).show(ui, |ui| {
        for label in ["Group", "Consumers", "Pending", "Last delivered", "Lag"] {
            ui.label(RichText::new(label).strong());
        }
        ui.end_row();
        for group in &stream.groups {
            ui.label(RichText::new(&group.name).color(green()));
            ui.label(fmt_count(group.consumers as f64));
            ui.label(RichText::new(fmt_count(group.pending as f64)).color(if group.pending > 0 { amber() } else { dim() }));
            ui.label(&group.last_delivered);
            ui.label(match group.lag {
                Some(lag) => RichText::new(fmt_count(lag as f64)).color(if lag > 0 { amber() } else { dim() }),
                None => RichText::new("unknown").color(dim()),
            });
            ui.end_row();
        }
    });
    ui.label(
        RichText::new(
            "Entries for the selected stream are shown in the key inspector. Trimming and \
             acknowledgement are destructive and are not exposed here yet.",
        )
        .color(dim())
        .small(),
    );
}
