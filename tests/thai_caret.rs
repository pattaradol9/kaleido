//! The chat composer's caret for Thai text.
//!
//! A user reported the caret landing inside the text instead of after the last typed character
//! (Thai vowels and tone marks are zero-width combining characters). The composer is a stock
//! `egui::TextEdit`, so the caret comes from egui's galley math; these tests pin the invariant
//! the report describes: after typing any prefix of a Thai sentence, the caret sits exactly at
//! the visual end of what is on screen — with the app's own fonts installed.
//!
//! The text that reaches the composer is written the way HarfBuzz shapes it (see
//! [`kaleido::thai`]): every `ำ` becomes a nikhahit plus a sara aa. The tests below type the
//! sentences the user reported — the ones with a `ำ` — and check the caret lands on the last
//! character, not inside the word.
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

/// The width of `text` as the composer lays it out.
fn width(ctx: &egui::Context, text: &str) -> f32 {
    let job = LayoutJob::simple(
        text.to_owned(),
        egui::FontId::proportional(13.0),
        egui::Color32::WHITE,
        f32::INFINITY,
    );
    ctx.fonts_mut(|f| f.layout_job(job)).size().x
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

/// The reported case: a word with a `ำ`. HarfBuzz shapes that sign as two glyphs, so the text
/// that reaches the composer is written the way the shaper writes it.
#[test]
fn the_caret_sits_at_the_end_of_a_word_with_a_sara_am() {
    let _runtime = runtime().enter();
    let ctx = egui::Context::default();
    kaleido::theme::install_fonts(&ctx);
    kaleido::theme::install_fallback_fonts(&ctx);
    ctx.begin_pass(Default::default());

    for sentence in [
        "ทำ",
        "ทำงาน",
        "ทำงานที่น้ำ",
        "คำสั่ง",
        "จำนวน",
        "สำหรับ",
        "กำหนด",
        "ค่ำ",
        "น้ำ",
        "ทำการแก้ไขเลย",
    ] {
        // What the composer holds once the raw input has been rewritten.
        let typed = kaleido::thai::decompose(sentence);
        let total = typed.chars().count();
        for count in 1..=total {
            let prefix: String = typed.chars().take(count).collect();
            let text_width = width(&ctx, &prefix);
            let caret = typed_caret_x(&ctx, &typed, count);
            // At the very end the caret must sit exactly at the text's right edge. Mid-word,
            // glyph positions are rounded to whole physical pixels while advances are not, so a
            // sub-pixel drift against the prefix's own width is fine.
            let tolerance = if count == total { 0.01 } else { 1.0 };
            assert!(
                (caret - text_width).abs() <= tolerance,
                "after typing {count}/{total} char(s) of {sentence:?}, the caret is at \
                 x={caret:.2} but the typed text ends at x={text_width:.2}"
            );
        }
    }
    let mut pass = ctx.end_pass();
    pass.textures_delta.clear();
}

/// Without the rewrite the caret lands inside the word: this is the bug the rewrite fixes, kept
/// here so the fix cannot be quietly dropped.
#[test]
fn a_sara_am_written_as_typed_moves_the_caret() {
    let _runtime = runtime().enter();
    let ctx = egui::Context::default();
    kaleido::theme::install_fonts(&ctx);
    kaleido::theme::install_fallback_fonts(&ctx);
    ctx.begin_pass(Default::default());

    let sentence = "ทำงาน";
    let total = sentence.chars().count();
    let caret = typed_caret_x(&ctx, sentence, total);
    let text_width = width(&ctx, sentence);
    assert!(
        (caret - text_width).abs() > 1.0,
        "the caret is expected to be off by more than a pixel here; it is at x={caret:.2} \
         while the text ends at x={text_width:.2}"
    );

    let mut pass = ctx.end_pass();
    pass.textures_delta.clear();
}

/// The buffer the composer holds has every `ำ` written the way HarfBuzz shapes it, so the
/// composer never sees the composed form.
#[test]
fn the_buffer_holds_the_text_the_way_harfbuzz_shapes_it() {
    let buffer = kaleido::thai::ThaiBuffer::new("ทำงาน");
    assert_eq!(buffer.as_str(), "ทํางาน");
    // The user reads it back as they typed it.
    assert_eq!(buffer.to_composed(), "ทำงาน");
}

/// Typing one character at a time leaves the buffer in the same shape as typing it all at once.
#[test]
fn typing_one_character_at_a_time_gives_the_same_text() {
    use egui::TextBuffer as _;
    use egui::text::CharIndex;

    let mut buffer = kaleido::thai::ThaiBuffer::default();
    for piece in ["ท", "ำ", "ง", "า", "น"] {
        let end = CharIndex(buffer.as_str().chars().count());
        buffer.insert_text(piece, end);
    }
    assert_eq!(buffer.as_str(), kaleido::thai::ThaiBuffer::new("ทำงาน").as_str());
    assert_eq!(buffer.to_composed(), "ทำงาน");
}

/// A `ำ` is one thing on screen, so one backspace removes it.
#[test]
fn a_backspace_removes_the_whole_sara_am() {
    use egui::TextBuffer as _;
    use egui::text::CCursor;

    let mut buffer = kaleido::thai::ThaiBuffer::new("ทำ");
    let end = CCursor::new(buffer.as_str().chars().count());
    buffer.delete_previous_char(end);
    assert_eq!(buffer.to_composed(), "ท");

    let mut buffer = kaleido::thai::ThaiBuffer::new("น้ำ");
    let end = CCursor::new(buffer.as_str().chars().count());
    buffer.delete_previous_char(end);
    assert_eq!(buffer.to_composed(), "น้");
}
