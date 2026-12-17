//! Reproduction for the chat transcript bouncing back up after its bottom is reached. The
//! harness mirrors the AI chat page's ScrollArea construction — stick-to-bottom, the message
//! spacing, the hover action bars' reserved row and floating overlay, geometric hover — then
//! wheels to the bottom with the pointer parked over the content and watches the scroll offset
//! frame by frame. A transcript that rests put passes; one that drifts prints its samples.

use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Pos2, Rect, Vec2};
use egui_kittest::Harness;

const AREA_ID: &str = "repro-transcript";

#[test]
fn the_transcript_rests_at_the_bottom_after_wheeling_down() {
    let samples: Arc<Mutex<Vec<(f32, f32)>>> = Arc::default();
    let sink = samples.clone();

    let mut harness = Harness::builder()
        .with_size(Vec2::new(720.0, 480.0))
        .wgpu()
        .build_ui(move |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let area_id = egui::Id::unique(AREA_ID);
                egui::ScrollArea::vertical()
                    .id_salt(area_id)
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.0;
                        for i in 0..30 {
                            let top = ui.cursor().top();
                            ui.label(format!(
                                "message {i} with a line of text long enough to wrap once or twice in a narrow transcript panel for sure"
                            ));
                            let band = Rect::from_min_max(
                                Pos2::new(ui.min_rect().left(), top),
                                Pos2::new(ui.min_rect().right(), ui.cursor().top()),
                            );
                            if i == 28 {
                                // The last question: the floating Edit bar borrows a child ui
                                // and never hands its bounds back to the parent's layout.
                                let row = Rect::from_min_size(
                                    Pos2::new(band.left(), band.bottom() - 2.0),
                                    Vec2::new(band.width(), 20.0),
                                );
                                if ui.rect_contains_pointer(band.union(row)) {
                                    let mut row_ui =
                                        ui.new_child(egui::UiBuilder::new().max_rect(row));
                                    row_ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |r| {
                                            r.spacing_mut().item_spacing.x = 8.0;
                                            r.add_space(8.0);
                                            let _ = r.button("Edit");
                                        },
                                    );
                                }
                            }
                            if i == 29 {
                                // The last answer: the Copy/Retry row's height is held open
                                // whether or not the buttons show, and the zone is hit-tested
                                // geometrically.
                                let row = Rect::from_min_size(
                                    Pos2::new(band.left(), band.bottom()),
                                    Vec2::new(band.width(), 24.0),
                                );
                                let hovered = ui.rect_contains_pointer(band.union(row));
                                ui.allocate_space(Vec2::new(band.width(), 24.0));
                                if hovered {
                                    ui.scope_builder(egui::UiBuilder::new().max_rect(row), |r| {
                                        r.with_layout(
                                            egui::Layout::left_to_right(Align::Center),
                                            |r| {
                                                r.spacing_mut().item_spacing.x = 8.0;
                                                r.add_space(8.0);
                                                let _ = r.button("Copy");
                                                let _ = r.button("Retry");
                                            },
                                        );
                                    });
                                }
                            }
                        }
                        let content_height = ui.min_rect().height();
                        let view_top = ui.clip_rect().top();
                        sink.lock().unwrap().push((content_height, view_top));
                    });
            });
        });

    // Build the transcript, then wheel to the bottom with the pointer parked over the tail.
    harness.run_steps(3);
    harness.hover_at(Pos2::new(360.0, 420.0));
    harness.step();
    for _ in 0..14 {
        harness.event(egui::Event::MouseWheel {
            source: egui::MouseWheelSource::Unknown,
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, -60.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
    }

    // Park with no further input: the view must stay exactly where the wheeling left it.
    for _ in 0..40 {
        harness.hover_at(Pos2::new(360.0, 420.0));
        harness.step();
    }

    let all_samples = samples.lock().unwrap().clone();
    eprintln!("all samples (content_height, offset): {all_samples:?}");

    // The last 40 samples are the parked frames; they must all agree.
    let offsets: Vec<f32> = all_samples[all_samples.len() - 40..]
        .iter()
        .map(|(_, offset)| *offset)
        .collect();
    let stable = offsets.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.001);
    assert!(stable, "the transcript drifted while parked: offsets {offsets:?}");
}
