//! The command palette (Ctrl+K or Ctrl+Shift+P): jump to any page or cluster by typing.

use super::{margin, margin_xy, space};
use eframe::egui::{self, Key, RichText};

use crate::app::{Action, App, Screen};
use crate::k8s::kinds::{self, Entry, Page};
use crate::theme::Palette;

#[derive(Default)]
pub struct PaletteState {
    query: String,
    selected: usize,
}

pub struct Item {
    pub label: String,
    pub action: Action,
}

pub fn items(app: &App) -> Vec<Item> {
    let mut items = Vec::new();
    if let Screen::Cluster(id) = &app.screen
        && let Some(view) = app.clusters.get(id)
        && let Some(conn) = view.conn()
    {
        let istio_setup = view.istio.setup(conn);
        for section in kinds::sidebar() {
            for entry in section.entries {
                let (title, page) = match entry {
                    Entry::Page(_, Page::IstioDashboard) if istio_setup => continue,
                    Entry::Page(t, page) => (super::cluster::page_title(&page, t, istio_setup).to_string(), page),
                    Entry::Kind(t, key) if conn.resource(key).is_some() => (t.to_string(), Page::Kind(key.into())),
                    Entry::Kind(..) => continue,
                };
                let label = if title == section.title {
                    title
                } else {
                    format!("{}: {title}", section.title)
                };
                items.push(Item {
                    label: format!("Go to {label}"),
                    action: Action::Navigate(page),
                });
            }
        }
        items.push(Item {
            label: "Open terminal".into(),
            action: Action::OpenTerminal,
        });
        items.push(Item {
            label: "Create resource with a form".into(),
            action: Action::CreateWithForm,
        });
        items.push(Item {
            label: "Create resource from YAML".into(),
            action: Action::Create,
        });
        let chat_keys = if cfg!(target_os = "macos") { "⌘J" } else { "Ctrl+J" };
        items.push(Item {
            label: format!("AI assistant ({chat_keys})"),
            action: Action::OpenChat,
        });
        items.push(Item {
            label: "Disconnect from this cluster".into(),
            action: Action::Disconnect(id.clone()),
        });
    }
    for c in &app.catalog.clusters {
        items.push(Item {
            label: format!("Cluster: {}", c.context),
            action: Action::Connect(c.id.clone()),
        });
    }
    for t in crate::theme::THEMES {
        items.push(Item {
            label: format!("Theme: {}", t.name),
            action: Action::SetTheme(t.id.to_string()),
        });
    }
    items.push(Item {
        label: "Catalog".into(),
        action: Action::ShowCatalog,
    });
    items.push(Item {
        label: "Preferences".into(),
        action: Action::ShowPreferences,
    });
    items.push(Item {
        label: "Add clusters from kubeconfig".into(),
        action: Action::AddKubeconfig,
    });
    items
}

/// Fuzzy subsequence match: every query character appears in order.
fn matches(label: &str, query: &str) -> bool {
    let mut chars = label.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .all(|q| chars.any(|c| c == q))
}

/// Items matching the query: those containing it as typed come first, then looser fuzzy matches.
fn filter<'a>(items: &'a [Item], query: &str) -> Vec<&'a Item> {
    let q = query.trim().to_lowercase();
    let mut out: Vec<&Item> = items.iter().filter(|i| matches(&i.label, query)).collect();
    out.sort_by_key(|i| !i.label.to_lowercase().contains(&q));
    out
}

/// The action under the cursor, used to preview themes while browsing.
pub fn highlighted<'a>(state: &PaletteState, items: &'a [Item]) -> Option<&'a Action> {
    filter(items, &state.query).get(state.selected).map(|i| &i.action)
}

/// Returns (closed, chosen action).
pub fn show(ctx: &egui::Context, state: &mut PaletteState, items: &[Item], p: &Palette) -> (bool, Option<Action>) {
    let filtered = filter(items, &state.query);
    let (up, down, enter, escape) = ctx.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
            i.consume_key(egui::Modifiers::NONE, Key::Enter),
            i.consume_key(egui::Modifiers::NONE, Key::Escape),
        )
    });
    if escape {
        return (true, None);
    }
    if down {
        state.selected = (state.selected + 1).min(filtered.len().saturating_sub(1));
    }
    if up {
        state.selected = state.selected.saturating_sub(1);
    }
    state.selected = state.selected.min(filtered.len().saturating_sub(1));
    if enter && let Some(item) = filtered.get(state.selected) {
        return (true, Some(item.action.clone()));
    }

    let mut chosen = None;
    let frame = egui::Frame::new()
        .fill(p.panel)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(super::radius::L)
        .inner_margin(margin(space::M))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 30,
            spread: 0,
            color: egui::Color32::from_black_alpha(90),
        });
    let area = egui::Modal::default_area(egui::Id::unique("command-palette"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 80.0));
    let modal = egui::Modal::new(egui::Id::unique("command-palette"))
        .area(area)
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(super::width::DIALOG_WIDE - 80.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut state.query)
                    .hint_text("Type a command, page, cluster or theme…")
                    .font(egui::FontId::proportional(super::text::L))
                    .margin(margin_xy(space::M, space::S))
                    .desired_width(f32::INFINITY),
            );
            r.request_focus();
            if r.changed() {
                state.selected = 0;
            }
            ui.add_space(space::S);
            super::scroll_within(
                ui,
                space::M,
                egui::ScrollArea::vertical().max_height(400.0),
                |area, ui| {
                    area.show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = space::XXS;
                        // A pointer left resting on the list must not take the selection back from
                        // the arrow keys on every frame.
                        let pointer_moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
                        for (i, item) in filtered.iter().enumerate().take(200) {
                            let selected = i == state.selected;
                            let (rect, r) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), super::size::NAV_ROW),
                                egui::Sense::click(),
                            );
                            if selected {
                                ui.painter().rect_filled(rect, 6.0, p.tint(p.accent, p.panel, 0.25));
                            } else if r.hovered() {
                                ui.painter().rect_filled(rect, 6.0, p.tint(p.text, p.panel, 0.06));
                            }
                            // "Theme: Nord" draws the category muted and the name in full colour.
                            let (prefix, rest) = match item.label.split_once(": ") {
                                Some((a, b)) => (format!("{a}: "), b.to_string()),
                                None => (String::new(), item.label.clone()),
                            };
                            let mut job = egui::text::LayoutJob::default();
                            let font = egui::FontId::proportional(super::text::M);
                            job.append(&prefix, 0.0, egui::TextFormat::simple(font.clone(), p.muted));
                            job.append(&rest, 0.0, egui::TextFormat::simple(font, p.text));
                            let galley = ui.painter().layout_job(job);
                            ui.painter().galley(
                                egui::pos2(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0),
                                galley,
                                p.text,
                            );
                            if selected {
                                r.scroll_to_me(None);
                            }
                            if r.hovered() && !selected && pointer_moved {
                                state.selected = i;
                            }
                            if r.clicked() {
                                chosen = Some(item.action.clone());
                            }
                        }
                        if filtered.is_empty() {
                            ui.label(RichText::new("No matching commands").color(p.muted));
                        }
                    })
                },
            );
        });
    let closed = chosen.is_some() || modal.should_close();
    (closed, chosen)
}

#[cfg(test)]
mod tests {
    #[test]
    fn fuzzy_matches_subsequence() {
        assert!(super::matches("Go to Workloads: Pods", "pods"));
        assert!(super::matches("Go to Workloads: Deployments", "wl dep"));
        assert!(!super::matches("Catalog", "pods"));
    }
}
