//! Release notes, drawn as cards: the change log dialog shows every release in `CHANGELOG.md`, and
//! the About dialog shows the notes of a newer release in the same style.

use eframe::egui::{self, Align, Color32, Layout, RichText};

use super::{card_frame, card_gap, dialog_footer, dialog_title, pill, space, tag, text, tool_button, width};
use crate::theme::{Palette, Weight as _};

/// The change log, as shipped with this build.
const CHANGELOG: &str = include_str!("../../CHANGELOG.md");

/// Draws the change log dialog's contents. Returns true when it should close.
pub fn show(ui: &mut egui::Ui, p: &Palette) -> bool {
    ui.set_width(width::DIALOG_WIDE);
    dialog_title(ui, "Change log", "Every release, newest first", p);
    let installed = env!("CARGO_PKG_VERSION");
    egui::ScrollArea::vertical()
        .max_height(440.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for release in parse(CHANGELOG) {
                card_frame(p).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    release_card(ui, &release, release.version == installed, p);
                });
                card_gap(ui);
            }
        });
    let mut close = false;
    dialog_footer(ui, |ui| {
        if tool_button(ui, "Close", p).clicked() {
            close = true;
        }
    });
    close
}

/// Draws Markdown release notes: headings as coloured tags, `- ` items as bullets and any other
/// line as muted text. Notes with nothing in them say so.
pub fn notes(ui: &mut egui::Ui, markdown: &str, p: &Palette) {
    let mut any = false;
    for raw in markdown.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if any {
            ui.add_space(space::XS);
        }
        any = true;
        if line.starts_with('#') {
            ui.add_space(space::S);
            section_heading(ui, line.trim_start_matches('#').trim(), p);
        } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            bullet(ui, item, p);
        } else {
            ui.add(egui::Label::new(RichText::new(line).size(text::M).color(p.muted)).wrap());
        }
    }
    if !any {
        ui.label(
            RichText::new("No release notes were published.")
                .size(text::M)
                .color(p.muted),
        );
    }
}

/// One release: its version and date, then each section as a tag over its items.
fn release_card(ui: &mut egui::Ui, release: &Release<'_>, installed: bool, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(release.version).size(text::L).semibold().color(p.text));
        if installed {
            pill(ui, "Installed", p.accent, p);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(release.date).size(text::S).color(p.muted));
        });
    });
    for section in &release.sections {
        ui.add_space(space::M);
        section_heading(ui, section.name, p);
        ui.add_space(space::XS);
        for item in &section.items {
            bullet(ui, item, p);
        }
    }
}

/// A section's name, as a tag coloured by what kind of change it lists.
fn section_heading(ui: &mut egui::Ui, name: &str, p: &Palette) {
    tag(ui, name, section_color(name, p), p);
}

/// Added, Changed and Fixed each have a colour; any other heading is muted.
fn section_color(name: &str, p: &Palette) -> Color32 {
    match name {
        "Added" => p.ok,
        "Changed" => p.accent,
        "Fixed" => p.warning,
        _ => p.muted,
    }
}

/// A list item with a bullet; long items wrap under the text, not under the bullet.
fn bullet(ui: &mut egui::Ui, item: &str, p: &Palette) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.label(RichText::new("•").size(text::M).color(p.muted));
        ui.add(egui::Label::new(RichText::new(item).size(text::M).color(p.text)).wrap());
    });
}

/// A release in the change log.
#[derive(Debug, PartialEq)]
struct Release<'a> {
    version: &'a str,
    date: &'a str,
    sections: Vec<Section<'a>>,
}

/// A heading such as "Added", with its bullet items.
#[derive(Debug, PartialEq)]
struct Section<'a> {
    name: &'a str,
    items: Vec<&'a str>,
}

/// Reads the subset of Markdown the change log uses: `## version — date` releases, `### section`
/// headings and `- ` items. Anything else, including the top-level title, is ignored.
fn parse(markdown: &str) -> Vec<Release<'_>> {
    let mut releases: Vec<Release> = Vec::new();
    for raw in markdown.lines() {
        let line = raw.trim_end();
        if let Some(head) = line.strip_prefix("## ") {
            let (version, date) = head.split_once(" — ").unwrap_or((head, ""));
            releases.push(Release {
                version,
                date,
                sections: Vec::new(),
            });
        } else if let Some(name) = line.strip_prefix("### ") {
            if let Some(release) = releases.last_mut() {
                release.sections.push(Section {
                    name,
                    items: Vec::new(),
                });
            }
        } else if let Some(item) = line.strip_prefix("- ")
            && let Some(section) = releases.last_mut().and_then(|r| r.sections.last_mut())
        {
            section.items.push(item);
        }
    }
    releases
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_changelog_lists_every_release_newest_first() {
        let releases = parse(CHANGELOG);
        let versions: Vec<&str> = releases.iter().map(|r| r.version).collect();
        assert_eq!(versions.first(), Some(&env!("CARGO_PKG_VERSION")));
        assert_eq!(versions.last(), Some(&"0.0.1-beta.1"));
        let beta3 = releases
            .iter()
            .find(|r| r.version == "0.0.1-beta.3")
            .expect("beta.3 is listed");
        assert_eq!(beta3.date, "2026-12-05");
        assert_eq!(beta3.sections[0].name, "Added");
        assert!(
            beta3.sections[0]
                .items
                .iter()
                .any(|item| item.starts_with("Deployment logs"))
        );
        assert!(releases.iter().all(|r| !r.sections.is_empty()));
    }
}
