//! "Why is Redis slow?" panel (spec sections 17, 24, 26).

use super::{require_connection, section, amber, dim, green, red};
use crate::advisor::{analyze, top_areas, Investigate, Severity};
use crate::app::App;
use crate::rds::Cmd;
use crate::util::fmt_ms;
use egui::{RichText, Ui};
use std::sync::Arc;

pub fn view(app: &mut App, ui: &mut Ui) {
    if !require_connection(app, ui) {
        return;
    }
    let Some(shared) = app.current().map(|h| Arc::clone(&h.state)) else { return };
    let (findings, latency_now, latency_before, has_memory, has_ttl) = {
        let Ok(state) = shared.lock() else { return };
        let findings = analyze(&state, &app.thresholds);
        // Compare the last minute against the preceding ten, when there is history.
        let now = crate::metrics::now_secs();
        let recent = state.metrics.get("latency_p50").and_then(|s| s.stats(now - 60.0, now));
        let earlier = state.metrics.get("latency_p50").and_then(|s| s.stats(now - 660.0, now - 60.0));
        (findings, recent, earlier, state.memory.is_some(), state.ttl.is_some())
    };

    ui.label(RichText::new("REDIS PERFORMANCE ANALYSIS").strong().size(17.0));
    ui.label(
        RichText::new(
            "Each line states what was measured. Recommendations are suggestions to investigate, \
             not guaranteed improvements - nothing here is applied automatically.",
        )
        .color(dim())
        .small(),
    );
    ui.add_space(8.0);

    // --- summary table ----------------------------------------------------
    egui::Grid::new("advisor-summary").num_columns(3).spacing([14.0, 6.0]).striped(true).show(ui, |ui| {
        for finding in &findings {
            let color = severity_color(finding.severity);
            ui.label(RichText::new(format!("[{}]", finding.severity.label())).color(color).strong());
            ui.label(RichText::new(&finding.area).strong());
            ui.label(RichText::new(&finding.headline).color(color));
            ui.end_row();
        }
    });

    // --- ranked investigation list ----------------------------------------
    let ranked = top_areas(&findings);
    ui.add_space(10.0);
    if ranked.is_empty() {
        ui.label(RichText::new("No conditions above the configured thresholds.").color(green()));
    } else {
        ui.label(RichText::new("Top areas to investigate").strong());
        for (index, finding) in ranked.iter().enumerate() {
            ui.label(format!("{}. {} - {}", index + 1, finding.area, finding.headline));
        }
    }

    // --- latency change ---------------------------------------------------
    if let (Some(now), Some(before)) = (latency_now, latency_before)
        && before.count > 5 && now.count > 2 {
            let change = now.avg / before.avg.max(f64::EPSILON);
            if change >= 1.5 || change <= 0.66 {
                ui.add_space(8.0);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(RichText::new("Observed latency change").strong());
                    ui.label(format!(
                        "Mean command latency moved from {} (previous 10 min) to {} (last minute).",
                        fmt_ms(before.avg),
                        fmt_ms(now.avg)
                    ));
                    ui.label(
                        RichText::new(format!(
                            "range {} to {} before, {} to {} now",
                            fmt_ms(before.min),
                            fmt_ms(before.max),
                            fmt_ms(now.min),
                            fmt_ms(now.max)
                        ))
                        .color(dim())
                        .small(),
                    );
                    ui.label(
                        RichText::new("Observed values from this tool's samples, not a claim about cause.")
                            .color(dim())
                            .small(),
                    );
                });
            }
        }

    // --- evidence and recommendations -------------------------------------
    section(ui, "Findings");
    let mut jump: Option<Investigate> = None;
    let mut run_memory = false;
    let mut run_ttl = false;

    egui::ScrollArea::vertical().id_salt("advisor-scroll").show(ui, |ui| {
        for finding in &findings {
            if finding.severity == Severity::Ok && finding.evidence.is_empty() {
                continue;
            }
            let color = severity_color(finding.severity);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("[{}]", finding.severity.label())).color(color).strong());
                    ui.label(RichText::new(&finding.area).strong());
                    ui.label(RichText::new(&finding.headline).color(color));
                });
                for line in &finding.evidence {
                    ui.label(RichText::new(format!("- {line}")).color(dim()).small());
                }
                if !finding.recommendation.is_empty() {
                    ui.label(RichText::new(&finding.recommendation).italics());
                }
                if finding.investigate != Investigate::None {
                    let label = match finding.investigate {
                        Investigate::Memory => "Inspect memory",
                        Investigate::Keys => "Inspect keys",
                        Investigate::Slowlog => "Inspect slow commands",
                        Investigate::Clients => "Inspect clients",
                        Investigate::Config => "Open configuration",
                        Investigate::Persistence => "Inspect persistence",
                        Investigate::Replication => "Inspect replication",
                        Investigate::Ttl => "Inspect TTL coverage",
                        Investigate::Host => "Inspect host",
                        Investigate::None => "",
                    };
                    if ui.button(label).clicked() {
                        jump = Some(finding.investigate);
                    }
                }
            });
            ui.add_space(4.0);
        }
    });

    section(ui, "Evidence not collected yet");
    ui.horizontal_wrapped(|ui| {
        if !has_memory && ui.button("Run memory analysis").clicked() {
            run_memory = true;
        }
        if !has_ttl && ui.button("Run TTL analysis").clicked() {
            run_ttl = true;
        }
        if has_memory && has_ttl {
            ui.label(RichText::new("Keyspace samples are available; re-run them from their tabs to refresh.").color(dim()).small());
        }
    });

    if run_memory {
        app.send_read(Cmd::AnalyzeMemory {
            sample_limit: app.analysis_ui.sample_limit,
            depth: app.analysis_ui.prefix_depth,
        });
        app.tab = crate::app::Tab::Memory;
    }
    if run_ttl {
        app.send_read(Cmd::AnalyzeTtl {
            sample_limit: app.analysis_ui.sample_limit,
            depth: app.analysis_ui.prefix_depth,
        });
        app.tab = crate::app::Tab::Ttl;
    }
    if let Some(target) = jump {
        app.jump(target);
    }
}

fn severity_color(severity: Severity) -> egui::Color32 {
    match severity {
        Severity::Critical => red(),
        Severity::Warn => amber(),
        Severity::Info => dim(),
        Severity::Ok => green(),
    }
}
