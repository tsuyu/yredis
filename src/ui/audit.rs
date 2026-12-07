//! Audit log viewer (spec section 19).

use super::{section, amber, dim, green, red};
use crate::app::App;
use crate::audit::AuditResult;
use crate::util::{ellipsize, fmt_time};
use egui::{RichText, Ui};
use egui_extras::{Column, TableBuilder};

pub fn view(app: &mut App, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Filter").color(dim()));
        ui.add(egui::TextEdit::singleline(&mut app.audit_filter).desired_width(240.0).hint_text("user, action, key"));
        if ui.button("Reload").clicked() {
            app.reload_audit();
        }
        if ui.button("Open folder").clicked() {
            let path = crate::config::data_dir();
            let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
        }
        ui.label(RichText::new(format!("{}", crate::audit::log_path().display())).color(dim()).small());
    });

    let needle = app.audit_filter.to_lowercase();
    let entries: Vec<_> = app
        .audit
        .iter()
        .filter(|entry| {
            needle.is_empty()
                || entry.action.to_lowercase().contains(&needle)
                || entry.target.to_lowercase().contains(&needle)
                || entry.user.to_lowercase().contains(&needle)
                || entry.server.to_lowercase().contains(&needle)
        })
        .cloned()
        .collect();

    section(ui, &format!("{} entries (newest first)", entries.len()));
    let table_height = (ui.available_height() - 20.0).max(120.0);
    TableBuilder::new(ui)
        .id_salt("audit")
        .striped(true)
        .max_scroll_height(table_height)
        .column(Column::auto().at_least(150.0))
        .column(Column::auto().at_least(90.0))
        .column(Column::auto().at_least(110.0))
        .column(Column::auto().at_least(150.0))
        .column(Column::remainder().at_least(180.0))
        .column(Column::auto().at_least(90.0))
        .header(20.0, |mut header| {
            for label in ["Timestamp", "User", "Server", "Action", "Target", "Result"] {
                header.col(|ui| {
                    ui.label(RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(20.0, entries.len(), |mut row| {
                let entry = &entries[row.index()];
                row.col(|ui| {
                    ui.label(RichText::new(fmt_time(entry.timestamp)).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&entry.user).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&entry.server).color(dim()).small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(&entry.action).color(green()).small());
                });
                row.col(|ui| {
                    let hover = format!(
                        "before: {}\nafter: {}\nrequest: {}{}",
                        entry.before.clone().unwrap_or_else(|| "-".into()),
                        entry.after.clone().unwrap_or_else(|| "-".into()),
                        entry.request_id,
                        entry.error.as_ref().map(|e| format!("\nerror: {e}")).unwrap_or_default()
                    );
                    ui.label(RichText::new(ellipsize(&entry.target, 60)).small()).on_hover_text(hover);
                });
                row.col(|ui| {
                    let color = match entry.result {
                        AuditResult::Success => green(),
                        AuditResult::Failure => red(),
                        AuditResult::Denied => amber(),
                    };
                    ui.label(RichText::new(entry.result.label()).color(color).small());
                });
            });
        });

    ui.label(
        RichText::new(
            "Records are appended as JSON lines and are never rewritten by this tool. Failed and \
             refused actions are recorded alongside successful ones.",
        )
        .color(dim())
        .small(),
    );
}
