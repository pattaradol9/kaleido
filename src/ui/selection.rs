//! The text highlighted in labels, which egui only gives out as a copy to the clipboard: the copy
//! is asked for, then taken before it gets there.

use super::space;
use eframe::egui;
use egui::text_selection::LabelSelectionState;

#[derive(Default)]
struct Grab {
    wanted: bool,
    text: Option<String>,
}

impl egui::Plugin for Grab {
    fn debug_name(&self) -> &'static str {
        "kaleido_selection_grab"
    }

    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        if !std::mem::take(&mut self.wanted) {
            return;
        }
        let commands = &mut output.platform_output.commands;
        // The labels' copy comes last, once every one of them has added its part.
        let copy = commands
            .iter()
            .rposition(|command| matches!(command, egui::OutputCommand::CopyText(_)));
        if let Some(egui::OutputCommand::CopyText(text)) = copy.map(|at| commands.remove(at)) {
            self.text = Some(text);
            ctx.request_repaint();
        }
    }
}

/// How near a side edge a highlight drag starts scrolling.
const SCROLL_ZONE: f32 = space::XL;
/// Points per second when the pointer is at the edge or past it.
const SCROLL_SPEED: f32 = 900.0;

/// Keeps the pointer of a highlight drag within the sides of its box: egui only extends a highlight
/// while the pointer is over text it can see, so one dragged past the edge would stop there.
#[derive(Default)]
struct Hold {
    sides: Option<egui::Rangef>,
}

impl egui::Plugin for Hold {
    fn debug_name(&self) -> &'static str {
        "kaleido_selection_hold"
    }

    fn input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        // Asked for again on every frame of the drag.
        let Some(sides) = self.sides.take() else {
            return;
        };
        for event in &mut input.events {
            if let egui::Event::PointerMoved(pos) = event {
                pos.x = sides.clamp(pos.x);
            }
        }
    }
}

/// Scrolls sideways along with a highlight dragged to the left or right edge of a scroll area.
/// Call inside the area, after its contents.
pub fn scroll_along(ui: &egui::Ui) {
    let view = ui.clip_rect();
    let (press, dragging, dt) = ui.input(|i| {
        let pointer = &i.pointer;
        let press = pointer
            .primary_down()
            .then(|| pointer.press_origin().zip(pointer.latest_pos()));
        (press.flatten(), pointer.is_decidedly_dragging(), i.stable_dt.min(0.1))
    });
    // A drag that began outside, on a scroll bar say, is not this box's.
    let Some((origin, pos)) = press.filter(|(origin, _)| view.contains(*origin)) else {
        return;
    };
    // Held from the press on, so that even a flick out of the box ends at its edge.
    ui.ctx().plugin_or_default::<Hold>().lock().sides = Some(view.x_range().shrink(1.0));
    let highlighting = ui
        .ctx()
        .plugin_opt::<LabelSelectionState>()
        .is_some_and(|selection| selection.lock().has_selection());
    if !dragging || !highlighting {
        return;
    }
    // Only towards the way the drag is going, so selecting downwards from the start of the lines
    // doesn't scroll them back.
    let depth = if pos.x > origin.x {
        (pos.x - (view.right() - SCROLL_ZONE)).max(0.0)
    } else {
        -(view.left() + SCROLL_ZONE - pos.x).max(0.0)
    };
    if depth != 0.0 {
        let step = (depth / SCROLL_ZONE).clamp(-1.0, 1.0) * SCROLL_SPEED * dt;
        // The delta moves the content, so it is the opposite of the way the view goes.
        ui.scroll_with_delta_animation(egui::vec2(-step, 0.0), egui::style::ScrollAnimation::none());
        ui.ctx().request_repaint();
    }
}

/// Asks for the highlighted text, leaving the clipboard alone. Call before the labels that hold it
/// are drawn; [`take`] has it on the next frame.
pub fn request(ctx: &egui::Context) {
    let highlighted = ctx
        .plugin_opt::<LabelSelectionState>()
        .is_some_and(|selection| selection.lock().has_selection());
    if highlighted {
        ctx.plugin_or_default::<Grab>().lock().wanted = true;
        ctx.input_mut(|input| input.events.push(egui::Event::Copy));
    }
}

/// The text [`request`] asked for, once.
pub fn take(ctx: &egui::Context) -> Option<String> {
    ctx.plugin_opt::<Grab>()?.lock().text.take()
}
