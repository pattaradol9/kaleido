//! The CIS Benchmarks page: the cluster against the CIS benchmark of the chosen platform, scored
//! per section, with the controls the API cannot see shown with the command to verify them.

use eframe::egui::{self, RichText};

use super::{SecurityState, status_color, titled};
use crate::security::{Benchmark, CisCheck, CisSection, CisStatus, ScanReport};
use crate::theme::{Palette, Weight as _};
use crate::ui as kit;
use crate::ui::{margin, space, text};

/// The page's own view state, kept while the page is closed.
#[derive(Default)]
pub(super) struct ViewState {
    /// Which platform's benchmark the checks follow; switching needs no scan again.
    pub(super) benchmark: Benchmark,
    /// The check shown in the detail card, by its id.
    pub(super) selected: Option<String>,
    /// Whether the table hides the checks that passed.
    pub(super) only_issues: bool,
}

pub(super) fn report(ui: &mut egui::Ui, state: &mut SecurityState, report: &ScanReport, p: &Palette) {
    let benchmark = state.cis.benchmark;
    let checks = report.cis_checks(benchmark);

    // The picker comes first: it decides which benchmark everything below follows.
    ui.horizontal(|ui| {
        kit::caption(ui, "Benchmark", p);
        ui.add_space(space::L);
        let items: Vec<(String, String)> = Benchmark::ALL
            .iter()
            .map(|b| {
                (
                    b.title().to_string(),
                    match b {
                        Benchmark::Kubernetes => "kubeadm / self-managed".to_string(),
                        Benchmark::Gke => "Google Kubernetes Engine".to_string(),
                        Benchmark::Eks => "Amazon EKS".to_string(),
                        Benchmark::Aks => "Azure Kubernetes Service".to_string(),
                    },
                )
            })
            .collect();
        let chosen = Benchmark::ALL.iter().position(|b| *b == benchmark);
        if let Some(index) = kit::select_menu(ui, benchmark.title(), 260.0, &items, chosen, p) {
            state.cis.benchmark = Benchmark::ALL[index];
            state.cis.selected = None;
        }
    });
    super::muted(ui, benchmark.detail(), p);
    ui.add_space(space::M);

    let count = |status: CisStatus| checks.iter().filter(|c| c.status == status).count();
    let tiles = [
        ("Passed", count(CisStatus::Pass), p.ok),
        ("Failed", count(CisStatus::Fail), p.error),
        ("Warnings", count(CisStatus::Warn), p.warning),
        ("Manual", count(CisStatus::Manual), p.pending),
        ("Skipped", count(CisStatus::Skipped), p.muted),
    ];
    kit::card_columns(ui, tiles.len(), |cols| {
        for (col, (label, count, color)) in cols.iter_mut().zip(&tiles) {
            let caption = match *label {
                "Manual" => "verify by hand",
                "Skipped" => "no evidence",
                _ => "checks",
            };
            crate::ui::overview::stat(col, label, &count.to_string(), caption, *color, p, |_| {});
        }
    });
    kit::card_gap(ui);

    super::notes_card(ui, report, benchmark, p);

    score(ui, report, benchmark, p);

    ui.horizontal(|ui| {
        kit::checkbox(ui, &mut state.cis.only_issues, "Show only what is not passing", p);
    });
    ui.add_space(space::M);

    for (index, section) in CisSection::ALL.iter().enumerate() {
        section_table(ui, state, checks, *section, index, p);
    }
}

/// The score card: the share of judged checks that pass, in one figure.
fn score(ui: &mut egui::Ui, report: &ScanReport, benchmark: Benchmark, p: &Palette) {
    let color = match report.cis_score(benchmark) {
        Some(score) if score >= 0.9 => p.ok,
        Some(score) if score >= 0.7 => p.warning,
        Some(_) => p.error,
        None => p.muted,
    };
    titled(
        ui,
        &format!("{} Benchmark", benchmark.title()),
        &format!("Kubernetes {}", report.server_version),
        p,
        |ui| {
            ui.horizontal(|ui| {
                let percent = report
                    .cis_score(benchmark)
                    .map(|score| format!("{} %", (score * 100.0).round() as i64))
                    .unwrap_or_else(|| "—".into());
                ui.label(RichText::new(percent).size(text::DISPLAY).semibold().color(color));
                ui.add_space(space::S);
                ui.label(
                    RichText::new("of the checks with a verdict pass; manual and skipped ones are not counted.")
                        .size(text::S)
                        .color(p.muted),
                );
            });
        },
    );
}

/// One section's table of checks.
fn section_table(
    ui: &mut egui::Ui,
    state: &mut SecurityState,
    all: &[CisCheck],
    section: CisSection,
    index: usize,
    p: &Palette,
) {
    let checks: Vec<&CisCheck> = all
        .iter()
        .filter(|check| check.section == section)
        .filter(|check| !state.cis.only_issues || check.status != CisStatus::Pass)
        .collect();
    if checks.is_empty() {
        return;
    }
    kit::section(ui, section.title(), p);
    super::muted(ui, section.source(), p);
    ui.add_space(space::S);
    titled(ui, "", &section_verdict(&checks), p, |ui| {
        let headers = [
            ("Id", Some(64.0)),
            ("Lvl", Some(44.0)),
            ("Control", None),
            ("Status", Some(92.0)),
        ];
        kit::data_table(
            ui,
            &format!("security-cis-{index}"),
            &headers,
            checks.len(),
            p,
            |ui, row, column| {
                let check = checks[row];
                match column {
                    0 => {
                        ui.add(
                            egui::Label::new(RichText::new(check.id).monospace().size(text::S).color(p.muted))
                                .truncate(),
                        );
                    }
                    1 => {
                        kit::tag(ui, &format!("L{}", check.level), p.muted, p);
                    }
                    2 => {
                        // The row's one click: opens the check's drawer, or closes it again when
                        // its drawer is already open.
                        if kit::link(ui, check.title, p) {
                            let open = state.cis.selected.as_deref() != Some(check.id);
                            state.cis.selected = open.then(|| check.id.to_string());
                        }
                    }
                    _ => {
                        kit::pill(ui, check.status.title(), status_color(check.status, p), p);
                    }
                }
            },
        );
    });
}

/// The section's short verdict, shown at the card's right end.
fn section_verdict(checks: &[&CisCheck]) -> String {
    let fails = checks.iter().filter(|c| c.status == CisStatus::Fail).count();
    let passes = checks.iter().filter(|c| c.status == CisStatus::Pass).count();
    if fails > 0 {
        format!("{fails} to fix")
    } else if checks.iter().all(|c| c.status == CisStatus::Skipped) {
        "no evidence".to_string()
    } else {
        format!("{passes} pass")
    }
}

/// The selected check's drawer, slid over the page from the right; the same floating frame the
/// resource details and the traffic drawer use. The check is looked up among every check of the
/// benchmark, so the drawer stays open even when the table hides it behind the filters.
pub(super) fn drawer(ui: &mut egui::Ui, state: &mut SecurityState, report: &ScanReport, p: &Palette) {
    let Some(id) = state.cis.selected.clone() else { return };
    let Some(check) = report
        .cis_checks(state.cis.benchmark)
        .iter()
        .find(|check| check.id == id)
    else {
        state.cis.selected = None;
        return;
    };
    let mut close = false;
    let area = ui
        .ctx()
        .data(|d| d.get_temp::<egui::Rect>(crate::ui::details::page_area_id()))
        .unwrap_or(ui.max_rect());
    crate::ui::details::shell(ui.ctx(), area, egui::Id::unique("security-cis-check"), p, |ui| {
        egui::Frame::new().inner_margin(margin(space::M)).show(ui, |ui| {
            detail(ui, check, &mut close, p);
        });
    });
    if close {
        state.cis.selected = None;
    }
}

/// The drawer's body: the check's verdict, the evidence and the remediation.
fn detail(ui: &mut egui::Ui, check: &CisCheck, close: &mut bool, p: &Palette) {
    ui.horizontal(|ui| {
        kit::pill(ui, check.status.title(), status_color(check.status, p), p);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::icon_button(ui, kit::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
        });
    });
    ui.add_space(space::XS);
    ui.add(egui::Label::new(RichText::new(check.title).size(text::XXL).semibold().color(p.text)).wrap());
    ui.add_space(space::XS);
    ui.label(
        RichText::new(format!(
            "{} · Level {} · {}",
            check.id,
            check.level,
            check.section.title()
        ))
        .size(text::S)
        .color(p.muted),
    );
    ui.add_space(space::M);
    kit::scroll_to_edge(ui, space::XL, |ui| {
        kit::card_rows(ui, p, |ui| {
            kit::kv_row(ui, "Evidence", p, |ui| {
                ui.add(egui::Label::new(RichText::new(&check.detail).color(p.text)).wrap());
            });
            if !check.fix.is_empty() {
                kit::kv_row(ui, "Remediation", p, |ui| {
                    ui.add(egui::Label::new(RichText::new(&check.fix).color(p.text)).wrap());
                });
            }
        });
    });
}
