//! The About dialog: the app's identity, and the update check. Checking, downloading and the result
//! are all drawn from [`update::State`], which the app keeps between openings. A newer release
//! shows its change log in the same cards as the in-app change log.

use eframe::egui::{self, RichText};

use super::glyph::Icon;
use super::{card, changelog, dialog_footer, icon_button, space, text, width};
use crate::app::Action;
use crate::theme::{Palette, Weight as _};
use crate::update::{self, State};

/// Draws the About dialog's contents. Returns true when it should close.
pub fn show(ui: &mut egui::Ui, p: &Palette, state: &mut State, actions: &mut Vec<Action>) -> bool {
    state.poll();
    ui.set_width(width::DIALOG_WIDE);
    let mut close = false;
    header(ui, p, &mut close, actions);
    ui.add_space(space::L);
    if let Some(next) = status(ui, state, p) {
        *state = next;
    }

    ui.add_space(space::M);
    let mut next = None;
    dialog_footer(ui, |ui| {
        next = buttons(ui, state, p, actions);
    });
    if let Some(next) = next {
        *state = next;
    }
    close
}

/// The logo, the name, the version and what the app does, with the project link and Close in the
/// top-right corner.
fn header(ui: &mut egui::Ui, p: &Palette, close: &mut bool, actions: &mut Vec<Action>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::M;
        ui.add(egui::Image::new(&super::logo(ui.ctx())).fit_to_exact_size(egui::vec2(56.0, 56.0)));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = space::XS;
            ui.label(RichText::new("Kaleido").size(text::XL).semibold().color(p.text));
            ui.label(
                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .size(text::S)
                    .color(p.muted),
            );
            ui.label(RichText::new(env!("CARGO_PKG_DESCRIPTION")).size(text::M).color(p.text));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            if icon_button(ui, Icon::Close, "Close", p).clicked() {
                *close = true;
            }
            if icon_button(ui, Icon::GitHub, "Source on GitHub", p).clicked() {
                actions.push(Action::OpenUrl(format!("https://github.com/{}", update::REPO)));
            }
        });
    });
}

/// A button in the dialog footer, sized to its label. Disabled ones are drawn but do nothing.
fn footer_button(ui: &mut egui::Ui, label: &str, primary: bool, enabled: bool, p: &Palette) -> egui::Response {
    let button = super::Button::new(label, p);
    let button = if primary { button.primary() } else { button };
    ui.add_enabled(enabled, button)
}

/// The bottom-right buttons for the current state, the main one rightmost. Returns the state to
/// move to, if one was asked for.
fn buttons(ui: &mut egui::Ui, state: &State, p: &Palette, actions: &mut Vec<Action>) -> Option<State> {
    let mut next = None;
    ui.spacing_mut().item_spacing.x = space::S;
    match state {
        State::Idle => {
            if footer_button(ui, "Check for updates", true, true, p).clicked() {
                next = Some(State::check(ui.ctx()));
            }
        }
        State::UpToDate | State::Failed(_) => {
            let label = if matches!(state, State::Failed(_)) {
                "Try again"
            } else {
                "Check again"
            };
            if footer_button(ui, label, false, true, p).clicked() {
                next = Some(State::check(ui.ctx()));
            }
        }
        State::Available(release) => {
            // A release with no build for this platform still shows Update, disabled.
            match &release.archive {
                Some(asset) if update::can_install(asset) => {
                    if footer_button(ui, "Update", true, true, p).clicked() {
                        next = Some(State::install(ui.ctx(), release.clone(), asset.clone()));
                    }
                }
                Some(asset) => {
                    if footer_button(ui, "Download", true, true, p).clicked() {
                        next = Some(State::download(ui.ctx(), release.clone(), asset.clone()));
                    }
                }
                None => {
                    footer_button(ui, "Update", true, false, p);
                }
            }
            if footer_button(ui, "Release page", false, true, p).clicked() {
                actions.push(Action::OpenUrl(release.page.clone()));
            }
        }
        State::Installed(_, path) => {
            if footer_button(ui, "Restart now", true, true, p).clicked() {
                actions.push(Action::Restart(path.clone()));
            }
        }
        State::Downloaded(path) => {
            let is_dmg = path.extension().is_some_and(|ext| ext == "dmg");
            if is_dmg && footer_button(ui, "Open installer", true, true, p).clicked() {
                actions.push(Action::OpenUrl(path.display().to_string()));
            }
            if footer_button(ui, "Show in folder", false, true, p).clicked() {
                let dir = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
                actions.push(Action::OpenUrl(dir));
            }
        }
        State::Checking(_) | State::Downloading(..) | State::Installing(..) => {}
    }
    next
}

/// The update section for the current state, in a card. Returns the state to move to, if a button
/// asked for one.
fn status(ui: &mut egui::Ui, state: &State, p: &Palette) -> Option<State> {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        match state {
            State::Idle => idle(ui, p),
            State::Checking(_) => busy(ui, "Checking for updates…", p),
            State::UpToDate => up_to_date(ui, p),
            State::Available(release) => available(ui, release, p),
            State::Downloading(release, _) => {
                let name = release.archive.as_ref().map_or("the update", |a| a.name.as_str());
                busy(ui, &format!("Downloading {name}…"), p)
            }
            State::Installing(release, _) => busy(ui, &format!("Installing Kaleido {}…", release.version), p),
            State::Installed(release, path) => installed(ui, &release.version.to_string(), path, p),
            State::Downloaded(path) => downloaded(ui, path, p),
            State::Failed(message) => failed(ui, message, p),
        }
    })
}

fn idle(ui: &mut egui::Ui, p: &Palette) -> Option<State> {
    ui.label(RichText::new("Kaleido checks GitHub for a newer release.").color(p.muted));
    None
}

fn up_to_date(ui: &mut egui::Ui, p: &Palette) -> Option<State> {
    ui.label(RichText::new("You're up to date").semibold().color(p.ok));
    None
}

/// A newer release: its name, its change log, and what the user can do with it.
fn available(ui: &mut egui::Ui, release: &update::Release, p: &Palette) -> Option<State> {
    ui.label(
        RichText::new(format!("Version {} is available", release.version))
            .size(text::L)
            .semibold()
            .color(p.accent),
    );
    ui.add_space(space::S);
    egui::ScrollArea::vertical()
        .max_height(280.0)
        .auto_shrink([false, true])
        .show(ui, |ui| changelog::notes(ui, &release.notes, p));
    if release.archive.is_none() {
        ui.add_space(space::S);
        ui.label(RichText::new("No build for this platform yet.").color(p.muted));
    }
    None
}

fn installed(ui: &mut egui::Ui, version: &str, path: &std::path::Path, p: &Palette) -> Option<State> {
    ui.label(
        RichText::new(format!("Kaleido {version} is installed"))
            .semibold()
            .color(p.ok),
    );
    ui.add_space(space::XS);
    ui.add(
        egui::Label::new(
            RichText::new(format!(
                "Restart Kaleido to run it. The new version is at {}.",
                path.display()
            ))
            .color(p.muted),
        )
        .wrap(),
    );
    None
}

fn downloaded(ui: &mut egui::Ui, path: &std::path::Path, p: &Palette) -> Option<State> {
    let is_dmg = path.extension().is_some_and(|ext| ext == "dmg");
    ui.label(RichText::new("Downloaded").semibold().color(p.ok));
    ui.add_space(space::XS);
    ui.add(egui::Label::new(RichText::new(format!("Saved to {}", path.display())).color(p.muted)).wrap());
    ui.add_space(space::XS);
    let hint = if is_dmg {
        "Open the installer, quit Kaleido, then drag Kaleido into Applications to replace it."
    } else {
        "Install it the way you installed Kaleido, then restart the app."
    };
    ui.add(egui::Label::new(RichText::new(hint).color(p.muted)).wrap());
    None
}

fn failed(ui: &mut egui::Ui, message: &str, p: &Palette) -> Option<State> {
    ui.add(egui::Label::new(RichText::new(message).color(p.error)).wrap());
    None
}

fn busy(ui: &mut egui::Ui, text: &str, p: &Palette) -> Option<State> {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.spinner();
        ui.label(RichText::new(text).color(p.muted));
    });
    None
}
