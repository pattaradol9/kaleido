//! The text highlighted in labels, which egui only gives out as a copy to the clipboard: the copy
//! is asked for, then taken before it gets there.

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
