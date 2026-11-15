//! Thai text, and the caret that follows it.
//!
//! Thai writes its vowels and tone marks after the consonant they belong to, so most of them are
//! combining marks that take up no space of their own. HarfBuzz — the shaper egui lays text out
//! with — decomposes one of them, `ำ` (SARA AM, U+0E33), into two glyphs: nikhahit (U+0E4D) and
//! sara aa (U+0E32). Both land in one cluster, so the row ends up with more glyphs than the text
//! has characters.
//!
//! egui's caret is placed by character index, but it reads the position off the glyph at that
//! index: `glyphs[index].pos.x`. With one character more than one glyph, every character after the
//! `ำ` is off by one, and the caret lands inside the word instead of after it.
//!
//! The fix is to keep the text in the form HarfBuzz itself produces: `ำ` written as nikhahit plus
//! sara aa. That gives one glyph per character, so the caret lands where it should, and it draws
//! exactly the same pixels — HarfBuzz re-joins the two marks into the same cluster either way.

/// SARA AM: the Thai sign that looks like a small circle on top of a vowel.
const SARA_AM: char = '\u{0E33}';
/// NIKHAHIT: the mark `ำ` is built from.
const NIKHAHIT: char = '\u{0E4D}';
/// SARA AA: the vowel `ำ` is built from.
const SARA_AA: char = '\u{0E32}';

/// The Thai marks that sit above the base consonant: the vowels and tone marks that follow it in
/// the text. The nikhahit of a `ำ` is moved back over these, as HarfBuzz does.
const ABOVE_BASE: &[char] = &[
    '\u{0E31}', // MAI HAN-AKAT
    '\u{0E34}', // SARA I
    '\u{0E35}', // SARA II
    '\u{0E36}', // SARA UE
    '\u{0E37}', // SARA UEE
    '\u{0E3B}', // PHINTHU
    '\u{0E47}', // MAITAIKHU
    '\u{0E48}', // MAI EK
    '\u{0E49}', // MAI THO
    '\u{0E4A}', // MAI TRI
    '\u{0E4B}', // MAI CHATTAWA
    '\u{0E4C}', // THANTHAKHAT
    '\u{0E4D}', // NIKHAHIT
    '\u{0E4E}', // YAMAKKAN
];

/// Writes `text` the way HarfBuzz shapes it: every `ำ` becomes a nikhahit followed by a sara aa,
/// with the nikhahit moved back over the above-base marks that came with it.
///
/// Text without a `ำ` is returned unchanged.
pub fn decompose(text: &str) -> String {
    if !text.contains(SARA_AM) {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len() + 8);
    // The above-base marks seen so far, waiting to see whether a `ำ` follows them.
    let mut marks: Vec<char> = Vec::new();
    for chr in text.chars() {
        if chr == SARA_AM {
            // The marks that came before the `ำ` belong to the same cluster: the nikhahit goes
            // in front of them, the way HarfBuzz reorders it.
            out.push(NIKHAHIT);
            out.extend(marks.drain(..));
            out.push(SARA_AA);
        } else if ABOVE_BASE.contains(&chr) {
            marks.push(chr);
        } else {
            // A consonant or a space ends the cluster: the marks belong to it, so they go first.
            out.extend(marks.drain(..));
            out.push(chr);
        }
    }
    out.extend(marks);
    out
}

/// Whether `text` holds a `ำ`, the sign that used to throw the caret off.
pub fn has_sara_am(text: &str) -> bool {
    text.contains(SARA_AM)
}

/// Puts the `ำ`s back together: a nikhahit followed by a sara aa becomes a sara am again.
///
/// The inverse of [`decompose`]. Text that goes out to the model is put back this way, so the
/// request reads as the user typed it.
pub fn compose(text: &str) -> String {
    if !text.contains(NIKHAHIT) {
        return text.to_owned();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != NIKHAHIT {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // The nikhahit and the sara aa around it are one cluster: the marks between them belong
        // to it and stay where they were.
        let mut j = i + 1;
        let mut marks = String::new();
        while j < chars.len() && ABOVE_BASE.contains(&chars[j]) {
            marks.push(chars[j]);
            j += 1;
        }
        if j < chars.len() && chars[j] == SARA_AA {
            // The marks came between the nikhahit and the sara aa, so they come before the
            // sara am again: `น้ำ` is n + mai tho + sara am.
            out.push_str(&marks);
            out.push(SARA_AM);
            i = j + 1;
        } else {
            // A nikhahit on its own is a sign of its own; leave it alone.
            out.push(NIKHAHIT);
            i += 1;
        }
    }
    out
}

/// Rewrites the text that comes in, so every `ำ` is written the way HarfBuzz shapes it.
///
/// Called on the raw input before egui sees it, so the caret — which egui places by character
/// index — stays where the user is typing. The text drawn is the same either way; see the module
/// comment.
pub fn fix_caret_in_raw_input(raw_input: &mut eframe::egui::RawInput) {
    for event in &mut raw_input.events {
        match event {
            eframe::egui::Event::Text(text) => {
                if has_sara_am(text) {
                    *text = decompose(text);
                }
            }
            eframe::egui::Event::Paste(text) => {
                if has_sara_am(text) {
                    *text = decompose(text);
                }
            }
            eframe::egui::Event::Ime(ime) => match ime {
                eframe::egui::ImeEvent::Preedit { text, .. } => {
                    if has_sara_am(text) {
                        *text = decompose(text);
                    }
                }
                eframe::egui::ImeEvent::Commit(text) => {
                    if has_sara_am(text) {
                        *text = decompose(text);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sara_am_becomes_a_nikhahit_and_a_sara_aa() {
        assert_eq!(decompose("ทำ"), "ทํา");
        assert_eq!(decompose("คำ"), "คํา");
        assert_eq!(decompose("ทำงาน"), "ทํางาน");
    }

    #[test]
    fn the_nikhahit_moves_in_front_of_the_marks_it_came_with() {
        // `น้ำ` is n + mai tho + sara am: the nikhahit goes in front of the mai tho.
        assert_eq!(decompose("น้ำ"), "นํ้า");
        // `ค่ำ` is k + mai ek + sara am.
        assert_eq!(decompose("ค่ำ"), "คํ่า");
    }

    #[test]
    fn text_without_a_sara_am_is_left_alone() {
        for text in ["hello", "ที่", "ไทย", "ทดสอบ", "แก้ไข"] {
            assert_eq!(decompose(text), text);
        }
    }

    #[test]
    fn every_decomposed_character_is_its_own_glyph() {
        // The whole point of the change: one glyph per character, so egui's caret lands right.
        assert_eq!(decompose("ทำ").chars().count(), 3);
        assert_eq!(decompose("น้ำ").chars().count(), 4);
    }

    #[test]
    fn composing_is_the_inverse_of_decomposing() {
        for text in ["ทำ", "น้ำ", "ค่ำ", "ทำงาน", "คำสั่ง", "สำหรับ", "จำนวน"] {
            assert_eq!(compose(&decompose(text)), text);
        }
    }

    #[test]
    fn a_nikhahit_on_its_own_is_left_alone() {
        // `ํ` is a sign of its own; it only becomes a `ำ` together with a sara aa.
        assert_eq!(compose("ทํ"), "ทํ");
        assert_eq!(compose("ไทย"), "ไทย");
    }
}
