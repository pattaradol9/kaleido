//! The chat composer's caret for Thai text.
//!
//! A user reported the caret landing inside the text instead of after the last typed character
//! (Thai vowels and tone marks are zero-width combining characters). The composer is a stock
//! `egui::TextEdit`, so the caret comes from egui's galley math; these tests pin the invariant
//! the report describes: after typing any prefix of a Thai sentence, the caret sits exactly at
//! the visual end of what is on screen — with the app's own fonts installed.
//!
//! One harness could not reproduce the report (kittest injects `egui::Event`s directly, so the
//! winit/IME stack is bypassed); if it comes back, reproduce it through the real window first.

use eframe::egui;
use egui::epaint::text::cursor::CCursor;
use egui::epaint::text::{CharIndex, LayoutJob};

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("tokio runtime"))
}

/// The caret x of a `TextEdit` whose buffer holds `typed` characters: what egui paints from a
/// CCursor at the char count, as typing leaves it.
fn typed_caret_x(ctx: &egui::Context, text: &str, typed: usize) -> f32 {
    let job = LayoutJob::simple(
        text.to_owned(),
        egui::FontId::proportional(13.0),
        egui::Color32::WHITE,
        f32::INFINITY,
    );
    ctx.fonts_mut(|f| f.layout_job(job))
        .pos_from_cursor(CCursor {
            index: CharIndex(typed),
            prefer_next_row: false,
        })
        .min
        .x
}

#[test]
fn the_caret_sits_at_the_end_of_every_typed_prefix() {
    let _runtime = runtime().enter();
    let ctx = egui::Context::default();
    kaleido::theme::install_fonts(&ctx);
    kaleido::theme::install_fallback_fonts(&ctx);
    ctx.begin_pass(Default::default());

    // Base characters only, then sentences with zero-width combining marks mid-word and at the
    // end (สระบน/ล่าง วรรณยุกต์), like a real Thai chat message.
    for sentence in [
        "hello world",
        "ทดสอบระบบภาษาไทย",
        "ทดสอบภาษาไทยได้",
        "ผู้ใช้ทดสอบภาษาไทยได้ค่ะ",
    ] {
        let total = sentence.chars().count();
        for typed in 1..=total {
            let prefix: String = sentence.chars().take(typed).collect();
            let job = LayoutJob::simple(
                prefix.clone(),
                egui::FontId::proportional(13.0),
                egui::Color32::WHITE,
                f32::INFINITY,
            );
            let width = ctx.fonts_mut(|f| f.layout_job(job)).size().x;
            let caret = typed_caret_x(&ctx, sentence, typed);
            // At the very end the caret must sit exactly at the text's right edge — the reported
            // bug. Mid-word, glyph positions are rounded to whole physical pixels while advances
            // are not, so a sub-pixel drift against the prefix's own width is fine.
            let tolerance = if typed == total { 0.01 } else { 1.0 };
            assert!(
                (caret - width).abs() <= tolerance,
                "after typing {typed}/{total} char(s) of {sentence:?}, the caret is at \
                 x={caret:.2} but the typed text ends at x={width:.2}"
            );
        }
    }
    let mut pass = ctx.end_pass();
    pass.textures_delta.clear();
}
