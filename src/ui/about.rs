//! The About dialog: the logo, the version, and the update check. Checking, downloading and the
//! result are all drawn from [`update::State`], which the app keeps between openings.

use eframe::egui::{self, Align, Layout, RichText};

use super::{dialog_footer, link, primary_button, space, tool_button};
use crate::app::Action;
use crate::theme::Palette;
use crate::theme::Weight as _;
use crate::update::{self, Release, State};

/// Draws the About dialog's contents. Returns true when it should close.
pub fn show(ui: &mut egui::Ui, p: &Palette, state: &mut State, actions: &mut Vec<Action>) -> bool {
    state.poll();
    let mut next = None;
    ui.vertical_centered(|ui| {
        ui.add(egui::Image::new(&super::logo(ui.ctx())).fit_to_exact_size(egui::vec2(64.0, 64.0)));
        ui.add_space(space::M);
        ui.label(RichText::new("Kaleido").size(super::text::XXL).semibold().color(p.text));
        ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(p.muted));
        ui.add_space(space::S);
        ui.label(RichText::new(env!("CARGO_PKG_DESCRIPTION")).color(p.text));
        ui.add_space(space::L);
        next = status(ui, state, p, actions);
    });
    if let Some(next) = next {
        *state = next;
    }

    let mut close = false;
    dialog_footer(ui, |ui| {
        if tool_button(ui, "Close", p).clicked() {
            close = true;
        }
        if link(ui, "Source on GitHub", p) {
            actions.push(Action::OpenUrl(format!("https://github.com/{}", update::REPO)));
        }
    });
    close
}

/// The update section for the current state. Returns the state to move to, if a button asked for
/// one.
fn status(ui: &mut egui::Ui, state: &State, p: &Palette, actions: &mut Vec<Action>) -> Option<State> {
    let mut next = None;
    match state {
        State::Idle => {
            muted(ui, "Kaleido checks GitHub for a newer release.", p);
            ui.add_space(space::S);
            if primary_button(ui, "Check for updates", p).clicked() {
                next = Some(State::check(ui.ctx()));
            }
        }
        State::Checking(_) => {
            busy(ui, "Checking for updates…", p);
        }
        State::UpToDate => {
            ui.label(RichText::new("You're up to date").semibold().color(p.ok));
            ui.add_space(space::S);
            if tool_button(ui, "Check again", p).clicked() {
                next = Some(State::check(ui.ctx()));
            }
        }
        State::Available(release) => {
            ui.label(
                RichText::new(format!("Version {} is available", release.version))
                    .semibold()
                    .color(p.accent),
            );
            notes(ui, release, p);
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                if let Some(asset) = &release.archive {
                    if update::can_install(asset) {
                        if primary_button(ui, "Download and install", p).clicked() {
                            next = Some(State::install(ui.ctx(), release.clone(), asset.clone()));
                        }
                    } else if primary_button(ui, "Download", p).clicked() {
                        next = Some(State::download(ui.ctx(), release.clone(), asset.clone()));
                    }
                } else {
                    muted(ui, "No build for this platform yet.", p);
                }
                if tool_button(ui, "Release page", p).clicked() {
                    actions.push(Action::OpenUrl(release.page.clone()));
                }
            });
            if let Some(asset) = &release.archive {
                muted(ui, &asset.name, p);
            }
        }
        State::Downloading(release, _) => {
            let name = release.archive.as_ref().map_or("the update", |a| a.name.as_str());
            busy(ui, &format!("Downloading {name}…"), p);
        }
        State::Installing(release, _) => {
            busy(ui, &format!("Installing Kaleido {}…", release.version), p);
        }
        State::Installed(release, path) => {
            ui.label(
                RichText::new(format!("Kaleido {} is installed", release.version))
                    .semibold()
                    .color(p.ok),
            );
            ui.add_space(space::XS);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Restart Kaleido to run it. The new binary is at {}.",
                        path.display()
                    ))
                    .color(p.muted),
                )
                .wrap(),
            );
            ui.add_space(space::S);
            if primary_button(ui, "Restart now", p).clicked() {
                actions.push(Action::Restart(path.clone()));
            }
        }
        State::Downloaded(path) => {
            let dir = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
            ui.label(RichText::new("Downloaded").semibold().color(p.ok));
            ui.add_space(space::XS);
            ui.add(egui::Label::new(RichText::new(format!("Saved to {}", path.display())).color(p.muted)).wrap());
            ui.add_space(space::XS);
            if path.extension().is_some_and(|ext| ext == "dmg") {
                muted(
                    ui,
                    "Open the installer, quit Kaleido, then drag Kaleido into Applications to replace it.",
                    p,
                );
            } else {
                muted(ui, "Install it the way you installed Kaleido, then restart the app.", p);
            }
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                if path.extension().is_some_and(|ext| ext == "dmg") && primary_button(ui, "Open installer", p).clicked()
                {
                    actions.push(Action::OpenUrl(path.display().to_string()));
                }
                if primary_button(ui, "Show in folder", p).clicked() {
                    actions.push(Action::OpenUrl(dir));
                }
            });
        }
        State::Failed(message) => {
            ui.add(egui::Label::new(RichText::new(message).color(p.error)).wrap());
            ui.add_space(space::S);
            if tool_button(ui, "Try again", p).clicked() {
                next = Some(State::check(ui.ctx()));
            }
        }
    }
    next
}

/// The release notes in a scrollable card, left-aligned. Empty notes show nothing.
pub(super) fn notes(ui: &mut egui::Ui, release: &Release, p: &Palette) {
    let text = release.notes.trim();
    if text.is_empty() {
        return;
    }
    ui.add_space(space::M);
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
            super::scroll_within(
                ui,
                space::L,
                egui::ScrollArea::vertical().max_height(132.0),
                |area, ui| {
                    area.show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(text).color(p.muted)).wrap());
                    })
                },
            );
        });
    });
}

fn muted(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(RichText::new(text).color(p.muted));
}

fn busy(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.spinner();
        ui.label(RichText::new(text).color(p.muted));
    });
}
