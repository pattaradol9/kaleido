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
            // The nikhahit goes in front of the marks that came with the base, the way HarfBuzz
            // reorders it: `น้ำ` is n, nikhahit, mai tho, sara aa.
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

/// The character ranges of the text that make up one `ำ`: the nikhahit, the marks that came with
/// it and the sara aa.
///
/// A `ำ` is one character on screen but two in the buffer, so egui's backspace would take two
/// presses to remove it. These ranges say which characters belong together, so a buffer can
/// delete them in one go.
pub fn sara_am_groups(text: &str) -> Vec<std::ops::Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let mut groups = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != NIKHAHIT {
            i += 1;
            continue;
        }
        // The nikhahit carries the marks that follow it, and the sara aa closes the cluster.
        let mut j = i + 1;
        while j < chars.len() && ABOVE_BASE.contains(&chars[j]) && chars[j] != NIKHAHIT {
            j += 1;
        }
        if j < chars.len() && chars[j] == SARA_AA {
            groups.push(i..j + 1);
            i = j + 1;
        } else {
            // A nikhahit on its own is a sign of its own.
            groups.push(i..i + 1);
            i += 1;
        }
    }
    groups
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

/// Puts the text in the order HarfBuzz shapes it: the nikhahit of a `ำ` in front of the marks
/// that came with the base consonant.
///
/// The marks can arrive after the `ำ` — `น้ำ` is typed as n, mai tho, sara am — and HarfBuzz
/// only shapes the nikhahit as the nikhahit when it comes first. So the text is put in order
/// again after every keystroke.
pub fn rearrange(text: &str) -> String {
    if !text.contains(NIKHAHIT) {
        return text.to_owned();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        // A `ำ` is a nikhahit and a sara aa; the base's own marks may sit between them, and may
        // also sit in front of the nikhahit, when they were typed before the `ำ` arrived.
        let Some((nikhahit, sara_aa)) = find_sara_am(&chars, i) else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        // The cluster is the base consonant, its marks, the nikhahit and the sara aa. The
        // nikhahit goes in front of the marks, the way HarfBuzz orders it.
        let mut marks = String::new();
        for chr in &chars[nikhahit + 1..sara_aa] {
            marks.push(*chr);
        }
        // The marks that came in front of the nikhahit: they are the base's own, and they have to
        // follow the nikhahit now.
        for chr in &chars[i..nikhahit] {
            marks.insert(0, *chr);
        }
        out.push(NIKHAHIT);
        out.push_str(&marks);
        out.push(SARA_AA);
        i = sara_aa + 1;
    }
    out
}

/// The nikhahit and the sara aa of the `ำ` that ends at or after `from`.
///
/// The nikhahit comes first, then the base's own marks, then the sara aa.
fn find_sara_am(chars: &[char], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < chars.len() {
        if chars[i] == NIKHAHIT {
            // The sara aa must follow, with only the base's marks in between.
            let mut j = i + 1;
            while j < chars.len() && ABOVE_BASE.contains(&chars[j]) && chars[j] != NIKHAHIT {
                j += 1;
            }
            if j < chars.len() && chars[j] == SARA_AA {
                return Some((i, j));
            }
            return None;
        }
        if !ABOVE_BASE.contains(&chars[i]) {
            // The base consonant: the cluster ends here.
            return None;
        }
        i += 1;
    }
    None
}

/// The two characters that make up a `ำ` in the buffer: the nikhahit and the sara aa.
///
/// The base's own marks sit between them, and they stay: `น้ำ` loses the `ำ` and keeps the `น้`.
/// The two are not next to each other, so a delete has to take them one after the other.
fn sara_am_parts(text: &str, from: usize, to: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    // The nikhahit is the first character of the cluster.
    let nikhahit = from;
    // The sara aa closes it: the marks in between are the base's own.
    let mut sara_aa = from + 1;
    while sara_aa < to && ABOVE_BASE.contains(&chars[sara_aa]) && chars[sara_aa] != NIKHAHIT {
        sara_aa += 1;
    }
    (nikhahit, sara_aa)
}

/// A text buffer that treats a `ำ` as the one thing the user sees: one character to delete, one
/// character to step over.
///
/// The buffer keeps the text in the form HarfBuzz shapes it — a `ำ` written as a nikhahit plus a
/// sara aa — so egui's caret lands where the user is typing (see the module comment). That makes
/// a `ำ` two characters in the buffer where the user sees one, so this buffer deletes the pair
/// together and steps over it as one.
///
/// Use it wherever the user types Thai.
#[derive(Default)]
pub struct ThaiBuffer {
    text: String,
}

impl ThaiBuffer {
    /// A buffer holding `text`, written the way HarfBuzz shapes it.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: decompose(&text.into()),
        }
    }

    /// The text as it is held: the `ำ`s written as a nikhahit plus a sara aa.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The text as the user wrote it: the `ำ`s put back together.
    pub fn to_composed(&self) -> String {
        compose(&self.text)
    }

    /// The text as the user wrote it, without the spaces around it.
    pub fn trimmed(&self) -> String {
        self.to_composed().trim().to_owned()
    }

    /// Whether the buffer holds nothing but whitespace.
    pub fn is_empty(&self) -> bool {
        self.text.chars().all(char::is_whitespace)
    }

    /// Takes the text out of the buffer, leaving it empty.
    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.text)
    }

    /// Empties the buffer.
    pub fn clear(&mut self) {
        self.text.clear();
    }

    /// The nikhahit and the sara aa that make up one `ำ`, as pairs of character indices.
    ///
    /// HarfBuzz writes a `ำ` as a nikhahit and a sara aa, with the marks that came with the base
    /// between them. The two signs are what makes it a `ำ`, so a delete takes just those two and
    /// leaves the marks alone: `น้ำ` loses its `ำ` and keeps the `น้`.
    fn sara_am_pairs(&self) -> Vec<(usize, usize)> {
        let chars: Vec<char> = self.text.chars().collect();
        let mut pairs = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != NIKHAHIT {
                i += 1;
                continue;
            }
            // The marks between the nikhahit and the sara aa belong to the same cluster, but
            // they are the base's own marks: they stay.
            let mut j = i + 1;
            while j < chars.len() && ABOVE_BASE.contains(&chars[j]) && chars[j] != NIKHAHIT {
                j += 1;
            }
            if j < chars.len() && chars[j] == SARA_AA {
                pairs.push((i, j + 1));
                i = j + 1;
            } else {
                i += 1;
            }
        }
        pairs
    }
}

impl eframe::egui::TextBuffer for ThaiBuffer {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.text
    }

    fn insert_text(&mut self, text: &str, char_index: eframe::egui::text::CharIndex) -> usize {
        // The text is shaped the way HarfBuzz shapes it, so a `ำ` typed on its own is written
        // the same way the buffer holds it.
        let shaped = decompose(text);
        let count = shaped.chars().count();
        let byte = self
            .text
            .char_indices()
            .nth(char_index.0)
            .map_or(self.text.len(), |(index, _)| index);
        self.text.insert_str(byte, &shaped);
        // The nikhahit of a `ำ` sits in front of the marks that came with the base, and those
        // marks may only have arrived after it: `น้ำ` is typed as n, mai tho, sara am. The whole
        // text is put in order again, so the nikhahit ends up in front of the mai tho.
        self.text = rearrange(&self.text);
        count
    }

    fn delete_char_range(&mut self, char_range: std::ops::Range<eframe::egui::text::CharIndex>) {
        let start = char_range.start.0.min(self.text.chars().count());
        let end = char_range.end.0.min(self.text.chars().count());
        if start >= end {
            return;
        }
        let byte_start = self
            .text
            .char_indices()
            .nth(start)
            .map_or(self.text.len(), |(index, _)| index);
        let byte_end = self
            .text
            .char_indices()
            .nth(end)
            .map_or(self.text.len(), |(index, _)| index);
        self.text.drain(byte_start..byte_end);
    }

    /// Deletes the character before the cursor — or the whole `ำ` it belongs to.
    fn delete_previous_char(&mut self, ccursor: eframe::egui::text::CCursor) -> eframe::egui::text::CCursor {
        let index = ccursor.index.0;
        if index == 0 {
            return ccursor;
        }
        // A `ำ` is one thing on screen: if the cursor sits after its sara aa, the sign goes —
        // the nikhahit and the sara aa with it, and the marks that came with the base left
        // alone.
        for (from, to) in self.sara_am_pairs() {
            if to == index && from < index {
                let (nikhahit, sara_aa) = sara_am_parts(&self.text, from, to);
                // The sara aa is the last character of the cluster; the nikhahit sits before the
                // base's marks. The marks in between stay.
                self.delete_char_range(
                    eframe::egui::text::CharIndex(sara_aa)..eframe::egui::text::CharIndex(sara_aa + 1),
                );
                self.delete_char_range(
                    eframe::egui::text::CharIndex(nikhahit)
                        ..eframe::egui::text::CharIndex(nikhahit + 1),
                );
                // The caret ends where the sign was: after the marks that came with the base,
                // which are the characters before the sara aa, less the nikhahit that went.
                return eframe::egui::text::CCursor {
                    index: eframe::egui::text::CharIndex(sara_aa - 1),
                    prefer_next_row: true,
                };
            }
        }
        self.delete_char_range(
            eframe::egui::text::CharIndex(index - 1)..eframe::egui::text::CharIndex(index),
        );
        eframe::egui::text::CCursor {
            index: eframe::egui::text::CharIndex(index - 1),
            prefer_next_row: true,
        }
    }

    fn type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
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
    fn the_nikhahit_goes_in_front_of_the_marks_when_they_arrive_later() {
        // `น้ำ` is typed as n, mai tho, sara am: the nikhahit has to end up in front of the mai
        // tho, or HarfBuzz shapes it as something else.
        assert_eq!(rearrange("น้ํา"), "นํ้า");
        assert_eq!(rearrange("นํ้า"), "นํ้า");
        // A nikhahit without its sara aa is a sign of its own.
        assert_eq!(rearrange("นํ"), "นํ");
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

    /// The buffer as it is when the user typed `pieces` one at a time.
    fn typed(pieces: &[&str]) -> ThaiBuffer {
        use eframe::egui::text::CharIndex;
        use eframe::egui::TextBuffer as _;

        let mut buffer = ThaiBuffer::default();
        for piece in pieces {
            let end = CharIndex(buffer.as_str().chars().count());
            buffer.insert_text(piece, end);
        }
        buffer
    }

    #[test]
    fn typing_thai_one_character_at_a_time_ends_up_the_same() {
        // `น้ำ` typed as n, mai tho, sara am: the marks end up behind the nikhahit, so HarfBuzz
        // shapes them the same as the composed form.
        assert_eq!(typed(&["น", "้", "ำ"]).as_str(), "นํ้า");
        assert_eq!(typed(&["ค", "่", "ำ"]).as_str(), "คํ่า");
        assert_eq!(typed(&["ท", "ำ"]).as_str(), "ทํา");
    }

    #[test]
    fn typing_thai_one_character_at_a_time_reads_back_as_it_was_typed() {
        assert_eq!(typed(&["น", "้", "ำ"]).to_composed(), "น้ำ");
        assert_eq!(typed(&["ท", "ำ", "ง", "า", "น"]).to_composed(), "ทำงาน");
    }

    /// The buffer as egui sees it, after one backspace at the end of it, and the caret's place.
    fn backspace(text: &str) -> (String, usize) {
        use eframe::egui::text::CCursor;
        use eframe::egui::TextBuffer as _;

        let mut buffer = ThaiBuffer::new(text);
        let end = CCursor::new(buffer.as_str().chars().count());
        let cursor = buffer.delete_previous_char(end);
        (buffer.to_composed(), cursor.index.0)
    }

    #[test]
    fn a_sara_am_is_deleted_in_one_go() {
        // `ทำ` is one thing on screen: one backspace leaves `ท`, with the caret after it.
        assert_eq!(backspace("ทำ"), ("ท".into(), 1));
        // `น้ำ` is n + mai tho + sara am: one backspace leaves `น้`.
        assert_eq!(backspace("น้ำ"), ("น้".into(), 2));
    }

    #[test]
    fn two_backspaces_leave_the_letter_before_the_water() {
        use eframe::egui::text::CCursor;
        use eframe::egui::TextBuffer as _;

        let mut buffer = ThaiBuffer::new("น้ำ");
        let mut cursor = CCursor::new(buffer.as_str().chars().count());
        cursor = buffer.delete_previous_char(cursor);
        cursor = buffer.delete_previous_char(cursor);
        assert_eq!(cursor.index.0, 1);
        assert_eq!(buffer.to_composed(), "น");
    }

    #[test]
    fn a_sara_am_is_deleted_as_one_from_the_middle_too() {
        use eframe::egui::text::CCursor;
        use eframe::egui::TextBuffer as _;

        let mut buffer = ThaiBuffer::new("ทำแล้ว");
        // The cursor sits right after the `ำ`.
        buffer.delete_previous_char(CCursor::new(3));
        assert_eq!(buffer.to_composed(), "ทแล้ว");
    }

    #[test]
    fn text_without_a_sara_am_is_deleted_one_character_at_a_time() {
        assert_eq!(backspace("ไทย"), ("ไท".into(), 2));
        assert_eq!(backspace("hello"), ("hell".into(), 4));
    }
}
