//! Real-time dashboard (spec section 4).

use super::{chart, kv, metric, range_picker, require_connection, section, severity_color, amber, dim, green, red};
use crate::app::App;
use crate::rds::Cmd;
use crate::util::{fmt_bytes, fmt_count, fmt_duration, fmt_ms, fmt_rate};
use egui::{RichText, Ui};
use std::sync::Arc;

pub fn view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let Ok(state) = shared.lock() else { return };

    let info = &state.info;
    let ops = state.metrics.last("ops").unwrap_or(0.0);
    let used = info.num("used_memory").unwrap_or(0.0);
    let peak = info.num("used_memory_peak").unwrap_or(0.0);
    let ratio = info.memory_ratio();
    let hit = info.hit_rate();
    let clients = info.num("connected_clients").unwrap_or(0.0);
    let blocked = info.num("blocked_clients").unwrap_or(0.0);
    let evicted = info.num("evicted_keys").unwrap_or(0.0);
    let expired = info.num("expired_keys").unwrap_or(0.0);
    let rejected = info.num("rejected_connections").unwrap_or(0.0);
    let frag = info.num("mem_fragmentation_ratio").unwrap_or(0.0);
    let cpu = state.metrics.last("cpu").unwrap_or(0.0);
    let net_in = state.metrics.last("net_in").unwrap_or(0.0);
    let net_out = state.metrics.last("net_out").unwrap_or(0.0);

    // A single headline verdict, mirroring the spec's REDIS HEALTH block.
    let (status, status_color) = health(&state, app);
    ui.horizontal(|ui| {
        ui.label(RichText::new(status).color(status_color).size(20.0).strong());
        ui.label(RichText::new(format!("Redis {}", info.text("redis_version"))).color(dim()));
        ui.label(RichText::new(format!("role {}", info.role())).color(dim()));
        ui.label(
            RichText::new(format!(
                "uptime {}",
                info.int("uptime_in_seconds").map(fmt_duration).unwrap_or_else(|| "-".into())
            ))
            .color(dim()),
        );
        ui.label(RichText::new(format!("{} keys", fmt_count(info.total_keys() as f64))).color(dim()));
    });
    ui.add_space(6.0);

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            metric(ui, "Commands/sec", fmt_rate(ops), Some(format!("{} total", fmt_count(info.num("total_commands_processed").unwrap_or(0.0)))), green());
            metric(
                ui,
                "Memory used",
                fmt_bytes(used),
                Some(match info.maxmemory() {
                    Some(max) => format!("of {} limit", fmt_bytes(max)),
                    None => "no maxmemory set".into(),
                }),
                ratio.map(|r| severity_color(r, app.thresholds.memory_warn, app.thresholds.memory_critical)).unwrap_or(green()),
            );
            metric(ui, "Memory peak", fmt_bytes(peak), Some(format!("fragmentation {frag:.2}")), if frag >= app.thresholds.fragmentation_warn { amber() } else { dim() });
            metric(
                ui,
                "Hit rate",
                hit.map(|h| format!("{:.1}%", h * 100.0)).unwrap_or_else(|| "-".into()),
                Some(format!(
                    "{} hits / {} misses",
                    fmt_count(info.num("keyspace_hits").unwrap_or(0.0)),
                    fmt_count(info.num("keyspace_misses").unwrap_or(0.0))
                )),
                match hit {
                    Some(h) if h * 100.0 < app.thresholds.hit_rate_warn => amber(),
                    _ => green(),
                },
            );
            metric(ui, "Connected clients", fmt_count(clients), Some(format!("{} blocked", fmt_count(blocked))), if blocked > 0.0 { amber() } else { green() });
            metric(ui, "Evicted keys", fmt_count(evicted), Some(format!("{} expired", fmt_count(expired))), if evicted > 0.0 { red() } else { green() });
            metric(ui, "Rejected connections", fmt_count(rejected), Some(format!("maxclients {}", info.text("maxclients"))), if rejected > 0.0 { amber() } else { green() });
            metric(ui, "Redis CPU", format!("{cpu:.0}%"), Some("share of one core".into()), if cpu > 85.0 { amber() } else { green() });
            metric(ui, "Network in", format!("{}/s", fmt_bytes(net_in)), None, dim());
            metric(ui, "Network out", format!("{}/s", fmt_bytes(net_out)), None, dim());
            metric(
                ui,
                "Persistence",
                info.text("rdb_last_bgsave_status").to_uppercase(),
                Some(format!(
                    "AOF {}",
                    if info.int("aof_enabled").unwrap_or(0) == 1 { "on" } else { "off" }
                )),
                if info.text("rdb_last_bgsave_status") == "ok" { green() } else { red() },
            );
            metric(
                ui,
                "Replication",
                info.role().to_uppercase(),
                Some(match info.role() {
                    "master" => format!("{} replica(s)", state.replicas.len()),
                    _ => format!("link {}", info.text("master_link_status")),
                }),
                match info.role() {
                    "slave" if info.text("master_link_status") != "up" => red(),
                    _ => green(),
                },
            );
        });

        ui.add_space(8.0);
        range_picker(app, ui);
        let window = app.window();

        section(ui, "Throughput");
        chart(ui, &state, "ops-chart", 150.0, window, &[("ops", "commands/sec", green())], fmt_count);

        section(ui, "Memory");
        chart(
            ui,
            &state,
            "mem-chart",
            150.0,
            window,
            &[("memory_used", "used", green()), ("memory_rss", "rss", amber())],
            fmt_bytes,
        );

        section(ui, "Clients");
        chart(
            ui,
            &state,
            "clients-chart",
            120.0,
            window,
            &[("clients", "connected", green()), ("blocked_clients", "blocked", red())],
            fmt_count,
        );

        section(ui, "Hit rate (%)");
        chart(ui, &state, "hit-chart", 110.0, window, &[("hit_rate", "hit rate", green())], |v| format!("{v:.0}%"));

        section(ui, "Network");
        chart(
            ui,
            &state,
            "net-chart",
            120.0,
            window,
            &[("net_in", "in", green()), ("net_out", "out", amber())],
            fmt_bytes,
        );

        section(ui, "Evictions and expirations (per second)");
        chart(
            ui,
            &state,
            "evict-chart",
            110.0,
            window,
            &[("evicted_rate", "evicted", red()), ("expired_rate", "expired", amber())],
            |v| format!("{v:.0}"),
        );

        if state.metrics.get("latency_p50").is_some_and(|s| !s.is_empty()) {
            section(ui, "Command latency (mean p50 across commands)");
            chart(ui, &state, "lat-chart", 110.0, window, &[("latency_p50", "p50", amber())], fmt_ms);
        }

        section(ui, "Server");
        egui::Grid::new("server-info").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            kv(ui, "Redis version", info.text("redis_version"));
            kv(ui, "Mode", info.text("redis_mode"));
            kv(ui, "OS", info.text("os"));
            kv(ui, "Process id", info.text("process_id"));
            kv(ui, "TCP port", info.text("tcp_port"));
            kv(ui, "Executable", info.text("executable"));
            kv(ui, "Config file", info.text("config_file"));
            kv(ui, "Allocator", info.text("mem_allocator"));
            kv(ui, "Connected clients", info.text("connected_clients"));
            kv(ui, "Total connections", info.text("total_connections_received"));
            kv(
                ui,
                "Keyspace",
                state
                    .info
                    .keyspace
                    .iter()
                    .map(|db| format!("db{}: {} keys ({} with TTL)", db.index, fmt_count(db.keys as f64), fmt_count(db.expires as f64)))
                    .collect::<Vec<_>>()
                    .join("   "),
            );
        });

        ui.add_space(6.0);
        ui.collapsing("Raw INFO output", |ui| {
            let mut raw = info.raw.clone();
            ui.add(
                egui::TextEdit::multiline(&mut raw)
                    .desired_rows(18)
                    .desired_width(f32::INFINITY)
                    .code_editor()
                    .interactive(false),
            );
        });
    });

    drop(state);
    if ui.input(|i| i.key_pressed(egui::Key::F5)) {
        app.send_read(Cmd::PollNow);
    }
}

/// One-word verdict for the header, derived from the same rules as the advisor.
fn health(state: &crate::rds::ServerState, app: &App) -> (&'static str, egui::Color32) {
    let findings = crate::advisor::analyze(state, &app.thresholds);
    let worst = findings.iter().map(|f| f.severity).max().unwrap_or(crate::advisor::Severity::Ok);
    match worst {
        crate::advisor::Severity::Critical => ("ATTENTION", red()),
        crate::advisor::Severity::Warn => ("DEGRADED", amber()),
        _ => ("HEALTHY", green()),
    }
}
