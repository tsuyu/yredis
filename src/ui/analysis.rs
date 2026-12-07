//! TTL management (spec section 7) and memory analyzer (spec section 8).
//!
//! Both walk the keyspace with SCAN in batches and report on a sample, so the
//! numbers are labelled as sampled unless the scan covered every key.

use super::{metric, require_connection, section, amber, dim, green, red};
use crate::app::App;
use crate::rds::Cmd;
use crate::util::{ago, ellipsize, fmt_bytes, fmt_count, fmt_duration, fmt_percent};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};
use std::sync::Arc;

/// Scan controls shared by both analyzers.
fn scan_controls(app: &mut App, ui: &mut Ui, busy: Option<String>, progress: Option<(u64, u64)>, run: Cmd) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Sample").color(dim()));
        ui.add_enabled_ui(!app.analysis_ui.full_scan, |ui| {
            ui.add(
                egui::DragValue::new(&mut app.analysis_ui.sample_limit)
                    .range(1_000..=50_000_000u64)
                    .speed(1000.0)
                    .suffix(" keys"),
            );
        });
        ui.checkbox(&mut app.analysis_ui.full_scan, "Scan every key");
        ui.label(RichText::new("Prefix depth").color(dim()));
        ui.add(egui::DragValue::new(&mut app.analysis_ui.prefix_depth).range(1..=5));

        let running = busy.is_some();
        ui.add_enabled_ui(!running, |ui| {
            if ui.button("Run analysis").clicked() {
                app.send_read(run.clone());
            }
        });
        if running {
            ui.spinner();
            if let Some((done, target)) = progress {
                ui.label(
                    RichText::new(if target > 0 {
                        format!("{} / {} keys", fmt_count(done as f64), fmt_count(target as f64))
                    } else {
                        format!("{} keys", fmt_count(done as f64))
                    })
                    .color(amber()),
                );
            }
            if ui.button("Cancel").clicked()
                && let Some(handle) = app.current() {
                    handle.cancel();
                }
        }
    });
    ui.label(
        RichText::new(
            "Sampling uses SCAN in batches with a short pause between them, so the server keeps \
             serving traffic. Full scans on a large keyspace take proportionally longer.",
        )
        .color(dim())
        .small(),
    );
}

fn sample_limit(app: &App) -> u64 {
    if app.analysis_ui.full_scan {
        0
    } else {
        app.analysis_ui.sample_limit
    }
}

// ------------------------------------------------------------------ memory

pub fn memory_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (info, analysis, busy, progress) = {
        let Ok(state) = shared.lock() else { return };
        (state.info.clone(), state.memory.clone(), state.busy.clone(), state.progress)
    };

    let used = info.num("used_memory").unwrap_or(0.0);
    ui.horizontal_wrapped(|ui| {
        metric(ui, "Used", fmt_bytes(used), Some(format!("rss {}", fmt_bytes(info.num("used_memory_rss").unwrap_or(0.0)))), green());
        metric(ui, "Peak", fmt_bytes(info.num("used_memory_peak").unwrap_or(0.0)), None, dim());
        metric(ui, "Dataset", fmt_bytes(info.num("used_memory_dataset").unwrap_or(0.0)), Some(format!("overhead {}", fmt_bytes(info.num("used_memory_overhead").unwrap_or(0.0)))), dim());
        metric(
            ui,
            "Fragmentation",
            format!("{:.2}", info.num("mem_fragmentation_ratio").unwrap_or(0.0)),
            Some(format!("allocator {}", info.text("mem_allocator"))),
            if info.num("mem_fragmentation_ratio").unwrap_or(0.0) >= app.thresholds.fragmentation_warn { amber() } else { green() },
        );
        metric(
            ui,
            "Limit",
            info.maxmemory().map(fmt_bytes).unwrap_or_else(|| "none".into()),
            Some(format!("policy {}", info.text("maxmemory_policy"))),
            if info.maxmemory().is_none() { amber() } else { green() },
        );
        metric(ui, "Lua / functions", fmt_bytes(info.num("used_memory_lua").unwrap_or(0.0)), Some(format!("scripts {}", info.text("number_of_cached_scripts"))), dim());
    });

    section(ui, "Memory by database");
    egui::Grid::new("memory-db").num_columns(3).striped(true).show(ui, |ui| {
        ui.label(RichText::new("Database").strong());
        ui.label(RichText::new("Keys").strong());
        ui.label(RichText::new("With TTL").strong());
        ui.end_row();
        for db in &info.keyspace {
            ui.label(format!("db{}", db.index));
            ui.label(fmt_count(db.keys as f64));
            ui.label(fmt_count(db.expires as f64));
            ui.end_row();
        }
    });

    section(ui, "Keyspace scan");
    let limit = sample_limit(app);
    scan_controls(app, ui, busy, progress, Cmd::AnalyzeMemory { sample_limit: limit, depth: app.analysis_ui.prefix_depth });

    let Some(analysis) = analysis else {
        ui.add_space(10.0);
        ui.label(RichText::new("Run the analysis to see memory by prefix and the largest keys.").color(dim()));
        return;
    };

    ui.add_space(6.0);
    let factor = analysis.extrapolation_factor();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!(
            "{} of {} keys sampled in db{}",
            fmt_count(analysis.sampled_keys as f64),
            fmt_count(analysis.total_keys_in_db as f64),
            analysis.db
        )));
        ui.label(RichText::new(format!("sampled bytes {}", fmt_bytes(analysis.sampled_bytes as f64))).color(dim()));
        ui.label(RichText::new(format!("average key {}", fmt_bytes(analysis.avg_key_bytes))).color(dim()));
        if let Some(at) = analysis.finished_at {
            ui.label(RichText::new(ago(at)).color(dim()).small());
        }
    });
    if !analysis.complete {
        ui.label(
            RichText::new(format!(
                "Partial scan: figures below cover the sample only. Scaled to the whole database they would be about {factor:.1}x larger."
            ))
            .color(amber())
            .small(),
        );
    }

    section(ui, "Top memory consumers by prefix");
    let total = analysis.sampled_bytes.max(1) as f64;
    TableBuilder::new(ui)
        .id_salt("prefix-table")
        .striped(true)
        .max_scroll_height(220.0)
        .column(Column::remainder().at_least(200.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(120.0))
        .header(20.0, |mut header| {
            for label in ["Prefix", "Keys", "Memory", "Share of sample"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, analysis.prefixes.len().min(100), |mut row| {
                let item = &analysis.prefixes[row.index()];
                row.col(|ui| {
                    ui.label(ellipsize(&item.prefix, 60));
                });
                row.col(|ui| {
                    ui.label(fmt_count(item.keys as f64));
                });
                row.col(|ui| {
                    ui.label(fmt_bytes(item.bytes as f64));
                });
                row.col(|ui| {
                    let share = item.bytes as f64 / total;
                    ui.add(egui::ProgressBar::new(share as f32).text(fmt_percent(share)).desired_height(12.0));
                });
            });
        });

    section(ui, "Largest keys");
    let threshold = app.thresholds.large_key_bytes;
    let mut inspect: Option<String> = None;
    TableBuilder::new(ui)
        .id_salt("largest-table")
        .striped(true)
        .max_scroll_height(260.0)
        .column(Column::remainder().at_least(220.0))
        .column(Column::auto().at_least(70.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(90.0))
        .header(20.0, |mut header| {
            for label in ["Key", "Type", "Memory", ""] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, analysis.largest.len(), |mut row| {
                let item = &analysis.largest[row.index()];
                row.col(|ui| {
                    ui.label(ellipsize(&item.key, 80)).on_hover_text(&item.key);
                });
                row.col(|ui| {
                    ui.label(RichText::new(item.key_type.label()).color(dim()).small());
                });
                row.col(|ui| {
                    let color = if item.memory_bytes >= threshold { red() } else { dim() };
                    ui.label(RichText::new(fmt_bytes(item.memory_bytes as f64)).color(color));
                });
                row.col(|ui| {
                    if ui.small_button("Inspect").clicked() {
                        inspect = Some(item.key.clone());
                    }
                });
            });
        });

    if let Some(key) = inspect {
        app.keys_ui.selected = Some(key.clone());
        app.keys_ui.value_page = 0;
        app.keys_ui.rename_input = key.clone();
        app.send_read(Cmd::InspectKey { key, page: 0 });
        app.tab = crate::app::Tab::Keys;
    }

    if let Some(worst) = analysis.largest.first()
        && worst.memory_bytes >= threshold {
            ui.add_space(6.0);
            egui::Frame::group(ui.style()).fill(super::danger_fill()).show(ui, |ui| {
                ui.label(RichText::new("Large key detected").color(red()).strong());
                ui.label(format!(
                    "{} - {} ({})",
                    worst.key,
                    fmt_bytes(worst.memory_bytes as f64),
                    worst.key_type.label()
                ));
                ui.label(
                    RichText::new(
                        "Inspect the key before acting on it. Deleting a large key synchronously \
                         blocks Redis; UNLINK or lazy-free is the safer path when removal is intended.",
                    )
                    .color(dim())
                    .small(),
                );
            });
        }
}

// --------------------------------------------------------------------- TTL

pub fn ttl_view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (info, analysis, busy, progress, db) = {
        let Ok(state) = shared.lock() else { return };
        (state.info.clone(), state.ttl.clone(), state.busy.clone(), state.progress, state.current_db)
    };

    if let Some(current) = info.keyspace.iter().find(|k| k.index == db) {
        ui.horizontal_wrapped(|ui| {
            metric(ui, "Keys in db", fmt_count(current.keys as f64), Some(format!("db{db}")), green());
            metric(ui, "With expiry", fmt_count(current.expires as f64), Some(fmt_percent(current.expires as f64 / current.keys.max(1) as f64)), dim());
            metric(ui, "Average TTL", fmt_duration((current.avg_ttl_ms / 1000) as i64), Some("as reported by INFO".into()), dim());
        });
    }

    section(ui, "TTL scan");
    let limit = sample_limit(app);
    scan_controls(app, ui, busy, progress, Cmd::AnalyzeTtl { sample_limit: limit, depth: app.analysis_ui.prefix_depth });

    let Some(analysis) = analysis else {
        ui.add_space(10.0);
        ui.label(RichText::new("Run the analysis to see the TTL distribution.").color(dim()));
        return;
    };

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        metric(ui, "Expiring < 1 min", fmt_count(analysis.expiring_under_1m as f64), None, amber());
        metric(ui, "Expiring < 5 min", fmt_count(analysis.expiring_under_5m as f64), None, amber());
        metric(ui, "Expiring < 1 hour", fmt_count(analysis.expiring_under_1h as f64), None, green());
        metric(ui, "Expiring later", fmt_count(analysis.expiring_over_1h as f64), None, green());
        metric(
            ui,
            "No expiration",
            fmt_count(analysis.no_expiry as f64),
            Some(fmt_percent(analysis.no_expiry as f64 / analysis.sampled_keys.max(1) as f64)),
            if analysis.no_expiry > 0 { amber() } else { green() },
        );
        metric(ui, "Average TTL", fmt_duration(analysis.avg_ttl_secs as i64), Some("of keys that expire".into()), dim());
    });

    ui.label(
        RichText::new(format!(
            "{} of {} keys sampled in db{}{}",
            fmt_count(analysis.sampled_keys as f64),
            fmt_count(analysis.total_keys_in_db as f64),
            analysis.db,
            if analysis.complete { " (complete)" } else { " (partial sample)" }
        ))
        .color(dim()),
    );

    let no_ttl_ratio = analysis.no_expiry as f64 / analysis.sampled_keys.max(1) as f64;
    if no_ttl_ratio > 0.5 && analysis.no_expiry > 1000 {
        ui.add_space(6.0);
        egui::Frame::group(ui.style()).fill(super::warn_fill()).show(ui, |ui| {
            ui.label(RichText::new("WARNING").color(amber()).strong());
            ui.label(format!(
                "{} sampled keys have no TTL ({} of the sample).",
                fmt_count(analysis.no_expiry as f64),
                fmt_percent(no_ttl_ratio)
            ));
            ui.label(
                RichText::new(
                    "Review whether these keys are expected to persist indefinitely. Under a \
                     volatile-* eviction policy they can never be evicted, so Redis will refuse \
                     writes once maxmemory is reached.",
                )
                .color(dim())
                .small(),
            );
        });
    }

    section(ui, "By prefix");
    let mut browse: Option<String> = None;
    TableBuilder::new(ui)
        .id_salt("ttl-prefix")
        .striped(true)
        .max_scroll_height(320.0)
        .column(Column::remainder().at_least(220.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(110.0))
        .column(Column::auto().at_least(130.0))
        .column(Column::auto().at_least(80.0))
        .header(20.0, |mut header| {
            for label in ["Prefix", "Keys", "Without TTL", "Coverage", ""] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(18.0, analysis.by_prefix.len(), |mut row| {
                let (prefix, keys, no_ttl) = &analysis.by_prefix[row.index()];
                row.col(|ui| {
                    ui.label(ellipsize(prefix, 60));
                });
                row.col(|ui| {
                    ui.label(fmt_count(*keys as f64));
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt_count(*no_ttl as f64)).color(if *no_ttl > 0 { amber() } else { dim() }));
                });
                row.col(|ui| {
                    let covered = 1.0 - (*no_ttl as f64 / (*keys).max(1) as f64);
                    ui.add(egui::ProgressBar::new(covered as f32).text(fmt_percent(covered)).desired_height(12.0));
                });
                row.col(|ui| {
                    if ui.small_button("Browse").clicked() {
                        browse = Some(prefix.clone());
                    }
                });
            });
        });

    if let Some(prefix) = browse {
        app.keys_ui.pattern = prefix;
        app.keys_ui.only_no_ttl = true;
        app.tab = crate::app::Tab::Keys;
        app.send_read(Cmd::ScanKeys { pattern: app.keys_ui.pattern.clone(), cursor: 0, key_type: None });
    }
}
