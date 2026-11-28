//! The Security pages: the Advisor's scan for risky configuration and the CIS Benchmark checks.
//! Both read one shared scan of the cluster, which runs in the background while the page shows its
//! progress; the reports are rebuilt by fixed rules, so the same cluster scans the same way.

mod advisor;
mod cis;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Color32, Layout, RichText};

use super::{pad, space, text, Button, Icon};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::security::{self, Benchmark, CisCheck, Finding, ScanProgress, ScanReport, Severity};
use crate::task::{poll, Task};
use crate::theme::{Palette, Weight as _};
use crate::ui as kit;

/// Which of the two pages is drawn; both share the one scan and its reports.
#[derive(Clone, Copy, PartialEq)]
enum Which {
    Advisor,
    Cis,
}

/// A scan in flight, its live progress and the last finished reports.
#[derive(Default)]
pub struct SecurityState {
    scan: Option<Task<ScanReport>>,
    progress: Arc<Mutex<ScanProgress>>,
    /// The last finished scan, shared because both pages read it.
    report: Option<Arc<ScanReport>>,
    advisor: advisor::ViewState,
    cis: cis::ViewState,
    /// Set for one frame when the toolbar's export button was clicked.
    ask_export: bool,
    export: Option<Task<Option<PathBuf>>>,
}

impl SecurityState {
    /// Whether a scan or an export is under way.
    pub fn busy(&self) -> bool {
        self.scan.is_some() || self.export.is_some()
    }
}

pub(super) fn advisor(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    show_page(ui, view, conn, p, actions, Which::Advisor);
}

pub(super) fn cis(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    show_page(ui, view, conn, p, actions, Which::Cis);
}

fn show_page(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
    which: Which,
) {
    let context = view.entry.context.clone();
    let state = &mut view.security;
    receive(state, actions);
    // Before the first scan the welcome card carries the one button; after it, the toolbar does.
    let run = if state.scan.is_some() || state.report.is_some() {
        toolbar(ui, state, p)
    } else {
        false
    };
    if state.scan.is_some() {
        progress_card(ui, state, p);
        return;
    }
    let Some(report) = state.report.clone() else {
        if welcome(ui, which, p) || run {
            start_scan(ui.ctx(), state, conn);
        }
        return;
    };
    if run {
        start_scan(ui.ctx(), state, conn);
    }
    kit::scroll_to_edge(ui, pad::PAGE_X, |ui| match which {
        Which::Advisor => advisor::report(ui, state, conn, &report, p, actions),
        Which::Cis => cis::report(ui, state, &report, p),
    });
    if which == Which::Cis {
        cis::drawer(ui, state, &report, p);
    }
    export_requested(ui.ctx(), state, &report, &context);
}

/// Takes in whatever background work has finished.
fn receive(state: &mut SecurityState, actions: &mut Vec<Action>) {
    if let Some(result) = poll(&mut state.scan) {
        match result {
            Ok(report) => {
                state.report = Some(Arc::new(report));
                state.advisor.expanded.clear();
                state.cis.selected = None;
            }
            Err(err) => actions.push(Action::Toast(format!("The scan failed: {err:#}"), true)),
        }
    }
    if let Some(result) = poll(&mut state.export) {
        match result {
            Ok(Some(path)) => actions.push(Action::Toast(format!("Saved to {}", path.display()), false)),
            Ok(None) => {}
            Err(err) => actions.push(Action::Toast(format!("{err:#}"), true)),
        }
    }
}

/// Starts the shared scan of the whole cluster.
fn start_scan(ctx: &egui::Context, state: &mut SecurityState, conn: &Arc<Connection>) {
    *state.progress.lock().unwrap() = ScanProgress::default();
    state.scan = Some(Task::spawn(
        ctx,
        security::run(conn.clone(), state.progress.clone(), ctx.clone()),
    ));
}

/// The page's row of actions: the scan button, the export, and when the last scan was.
fn toolbar(ui: &mut egui::Ui, state: &mut SecurityState, p: &Palette) -> bool {
    let mut run = false;
    let mut export = false;
    kit::toolbar(ui, |ui| {
        let busy = state.scan.is_some();
        run = ui
            .add_enabled(
                !busy,
                Button::new(if busy { "Scanning" } else { "Run scan" }, p)
                    .icon(Icon::Pulse)
                    .primary(),
            )
            .on_hover_text("Read the cluster's objects and run every Advisor and CIS check")
            .clicked();
        if state.report.is_some() {
            export = ui.add(Button::new("Export report", p)).clicked();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(report) = &state.report {
                ui.label(
                    RichText::new(format!("Last scanned {}", when(report.when)))
                        .size(text::S)
                        .color(p.muted),
                );
            }
        });
    });
    if export {
        state.ask_export = true;
    }
    run
}

/// Whether an export was asked for this frame, and starts it once: a file dialog runs in its own
/// task, the way every other export in the app does.
fn export_requested(ctx: &egui::Context, state: &mut SecurityState, report: &ScanReport, context: &str) {
    if !state.ask_export {
        return;
    }
    state.ask_export = false;
    let markdown = markdown(report, context, state.cis.benchmark);
    let name = format!(
        "kaleido-security-{}-{}.md",
        context.trim().to_lowercase().replace([' ', '/'], "-"),
        report.when.strftime("%Y%m%d-%H%M").to_string()
    );
    state.export = Some(Task::spawn(ctx, async move {
        let Some(file) = rfd::AsyncFileDialog::new()
            .set_title("Export the security report")
            .set_file_name(&name)
            .add_filter("Markdown", &["md"])
            .save_file()
            .await
        else {
            return Ok(None);
        };
        let path = file.path().to_path_buf();
        tokio::fs::write(&path, &markdown)
            .await
            .map_err(|err| anyhow::anyhow!("couldn't write {}: {err}", path.display()))?;
        Ok(Some(path))
    }));
}

/// The scan in progress: the phase it is in and how far along it is.
fn progress_card(ui: &mut egui::Ui, state: &SecurityState, p: &Palette) {
    let progress = state.progress.lock().unwrap().clone();
    kit::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(20.0).color(p.accent));
            ui.add_space(space::S);
            ui.label(RichText::new(&progress.phase).size(text::L).semibold().color(p.text));
        });
        ui.add_space(space::M);
        let fraction = if progress.steps == 0 {
            0.0
        } else {
            progress.step as f32 / progress.steps as f32
        };
        kit::bar(ui, fraction, p.accent, p);
        ui.add_space(space::XS);
        muted(ui, format!("Step {} of {}", progress.step, progress.steps), p);
    });
    kit::card_gap(ui);
}

/// What the page does before the first scan, and the one thing to do. Returns whether the scan
/// button was clicked.
fn welcome(ui: &mut egui::Ui, which: Which, p: &Palette) -> bool {
    let (title, detail) = match which {
        Which::Advisor => (
            "Security Advisor",
            "Scans the cluster for misconfigurations and risky settings: privileged containers, \
             root workloads, wildcard RBAC, missing network policies, exposed services and the \
             control plane's flags. Every finding says what it saw, why it matters and how to fix \
             it, and the page sums them into a report.",
        ),
        Which::Cis => (
            "CIS Benchmarks",
            "Checks the cluster against the CIS Kubernetes Benchmark: the control plane's and \
             etcd's flags, the policies the API can judge, and the kubelet controls, which need \
             node access and are listed with the command to verify each one by hand.",
        ),
    };
    let mut run = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.22).clamp(space::XXL, 160.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 16.0, p.tint(p.accent, p.bg, 0.12));
        Icon::Shield.paint(ui.painter(), rect.center(), 25.0, p.accent);
        ui.add_space(space::M);
        ui.label(RichText::new(title).size(text::XXL).semibold().color(p.text));
        ui.add_space(space::XS);
        let width = 520.0_f32.min(ui.available_width());
        ui.allocate_ui_with_layout(egui::vec2(width, 40.0), Layout::top_down(Align::Center), |ui| {
            ui.set_width(width);
            ui.add(egui::Label::new(RichText::new(detail).color(p.muted)).wrap());
        });
        ui.add_space(space::L);
        run = ui.add(Button::new("Run scan", p).icon(Icon::Pulse).primary()).clicked();
        ui.add_space(space::S);
        ui.label(
            RichText::new("The scan only reads the cluster; nothing is changed, and secrets are never read.")
                .size(text::S)
                .color(p.muted),
        );
    });
    run
}

/// A colour for a severity, shared by the pages, the pills and the report.
pub(super) fn severity_color(severity: Severity, p: &Palette) -> Color32 {
    match severity {
        Severity::Critical => p.error,
        Severity::High => p.warning,
        Severity::Medium => p.pending,
        Severity::Low | Severity::Info => p.muted,
    }
}

/// A colour for a CIS verdict.
pub(super) fn status_color(status: security::CisStatus, p: &Palette) -> Color32 {
    use security::CisStatus;
    match status {
        CisStatus::Pass => p.ok,
        CisStatus::Fail => p.error,
        CisStatus::Warn => p.warning,
        CisStatus::Manual => p.pending,
        CisStatus::Skipped => p.muted,
    }
}

/// A moment as the pages write it.
fn when(at: jiff::Timestamp) -> String {
    at.to_zoned(jiff::tz::TimeZone::system())
        .strftime("%-d %b %Y %H:%M")
        .to_string()
}

/// The notes of what the scan could not see, said once above the reports. The managed-control-plane
/// note belongs to the generic benchmark; a managed platform's manual checks already say the same.
fn notes_card(ui: &mut egui::Ui, report: &ScanReport, benchmark: Benchmark, p: &Palette) {
    let notes: Vec<&String> = report
        .notes
        .iter()
        .filter(|note| benchmark == Benchmark::Kubernetes || !note.contains("managed services"))
        .collect();
    if notes.is_empty() {
        return;
    }
    kit::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            Icon::Info.paint(
                ui.painter(),
                ui.cursor().center() + egui::vec2(8.0, 0.0),
                16.0,
                p.warning,
            );
            ui.add_space(space::L);
            ui.label(
                RichText::new("What the scan could not see")
                    .size(text::L)
                    .semibold()
                    .color(p.text),
            );
        });
        ui.add_space(space::S);
        for note in &notes {
            muted(ui, (*note).clone(), p);
        }
    });
    kit::card_gap(ui);
}

/// The whole report as Markdown, for the export.
pub(super) fn markdown(report: &ScanReport, context: &str, benchmark: Benchmark) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "# Security report — {context}");
    let _ = writeln!(
        out,
        "\nScanned {} · {} objects · Kubernetes {}",
        when(report.when),
        report.counted,
        report.server_version
    );
    let _ = writeln!(out, "\n## Advisor\n");
    for severity in Severity::ALL {
        let findings: Vec<&Finding> = report.by_severity(severity).collect();
        if findings.is_empty() {
            continue;
        }
        let _ = writeln!(out, "### {} ({})\n", severity.title(), findings.len());
        for finding in &findings {
            let _ = writeln!(
                out,
                "- **{}** — `{}`",
                crate::security::advisor::title(finding.check),
                finding.target
            );
            let _ = writeln!(out, "  - Why: {}", finding.why);
            let _ = writeln!(out, "  - Fix: {}", finding.fix);
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "## {} Benchmark\n", benchmark.title());
    for section in security::CisSection::ALL {
        let checks: Vec<&CisCheck> = report
            .cis_checks(benchmark)
            .iter()
            .filter(|c| c.section == section)
            .collect();
        if checks.is_empty() {
            continue;
        }
        let _ = writeln!(out, "### {}\n", section.title());
        for check in &checks {
            let _ = writeln!(
                out,
                "- **{}** (L{}) {} — **{}**: {}",
                check.id,
                check.level,
                check.title,
                check.status.title(),
                check.detail
            );
            if !check.fix.is_empty() {
                let _ = writeln!(out, "  - Fix: {}", check.fix);
            }
        }
        let _ = writeln!(out);
    }
    if !report.notes.is_empty() {
        let _ = writeln!(out, "## Notes\n");
        for note in &report.notes {
            let _ = writeln!(out, "- {note}");
        }
    }
    out
}

/// Shared pieces of the two pages.

/// A card as wide as the page, with a title and an optional note at its right end.
pub(super) fn titled<R>(
    ui: &mut egui::Ui,
    title: &str,
    note: &str,
    p: &Palette,
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let result = kit::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        if !title.is_empty() || !note.is_empty() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(text::L).semibold().color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(note).size(text::S).color(p.muted));
                });
            });
            ui.add_space(space::M);
        }
        body(ui)
    });
    kit::card_gap(ui);
    result
}

fn muted(ui: &mut egui::Ui, content: impl Into<String>, p: &Palette) {
    ui.add(egui::Label::new(RichText::new(content.into()).size(text::S).color(p.muted)).wrap());
}
