//! Guards for the rules in `docs/design.md`. They scan the UI source, so a change that goes around
//! the shared controls fails `cargo test` (and CI) instead of reaching review as a pixel mismatch.

use std::path::{Path, PathBuf};

fn sources() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                out.push((path, text));
            }
        }
    }
    let mut out = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
    out
}

/// Lines (outside this file) that contain `needle`, as `path:line`, unless the file is allowed.
fn offenders(needle: &str, allowed: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for (path, text) in sources() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "design_rules.rs" || allowed.contains(&name.as_str()) {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            if line.contains(needle) && !line.trim_start().starts_with("//") {
                found.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    found
}

fn assert_none(needle: &str, allowed: &[&str], use_instead: &str) {
    let found = offenders(needle, allowed);
    assert!(
        found.is_empty(),
        "`{needle}` is not allowed here, use {use_instead} (docs/design.md):\n{}",
        found.join("\n")
    );
}

#[test]
fn dropdowns_use_the_shared_select() {
    assert_none("egui::ComboBox", &[], "`ui::select` or `ui::select_menu`");
}

#[test]
fn number_inputs_use_the_shared_number_field() {
    assert_none("egui::DragValue", &["mod.rs"], "`ui::number_field`");
}

#[test]
fn text_inputs_use_the_shared_text_field() {
    // These build a field with extra behaviour on top of `text_edit`'s size and margins.
    assert_none(
        "egui::TextEdit::singleline",
        &["mod.rs", "palette.rs", "network.rs", "create.rs"],
        "`ui::text_field` or `ui::text_edit`",
    );
}

#[test]
fn buttons_have_one_size() {
    assert_none("small_button", &[], "`ui::Button`");
    for (path, text) in sources() {
        if path.ends_with("design_rules.rs") {
            continue;
        }
        let mut chain = String::new();
        for line in text.lines() {
            chain.push_str(line.trim());
            if line.trim_end().ends_with(';') || line.trim_end().ends_with('{') || line.trim_end().ends_with('}') {
                assert!(
                    !(chain.contains("Button::new(") && chain.contains(".small()") && !chain.contains("RichText")),
                    "{}: buttons have one size (docs/design.md): {chain}",
                    path.display()
                );
                chain.clear();
            }
        }
    }
}

#[test]
fn preferences_controls_use_the_shared_widths() {
    // A number literal as the width of a field in Preferences is a field that will not line up
    // with its neighbours: use `FIELD_WIDTH`.
    let prefs = sources()
        .into_iter()
        .find(|(path, _)| path.ends_with("prefs.rs"))
        .unwrap()
        .1;
    let mut found = Vec::new();
    for (index, line) in prefs.lines().enumerate() {
        let calls = ["super::text_field(", "super::select(", "super::number_field("];
        if calls.iter().any(|call| line.contains(call)) {
            let literal = line
                .rsplit(',')
                .nth(1)
                .is_some_and(|arg| arg.trim().parse::<f32>().is_ok());
            if literal {
                found.push(index + 1);
            }
        }
    }
    assert!(found.is_empty(), "prefs.rs lines use a literal field width: {found:?}");
}

/// Text in the interface takes a size from the [`super::text`] scale. These sizes are on it; a new
/// one is a text run that will not line up with the others on the page.
const TEXT_SCALE: &[&str] = &["11.0", "12.0", "13.0", "15.0", "17.0", "20.0", "24.0"];

#[test]
fn interface_text_uses_the_type_scale() {
    let painter_font = regex::Regex::new(r"FontId::(?:new|proportional)\(\s*(\d+\.\d+)\s*[,)]").unwrap();
    let mut found = Vec::new();
    for (path, text) in sources() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // The chat is a reading surface with its own scale (`text::*` in chat.rs), and sizes that
        // are not type — spinner diameters, drawn glyphs — are not text.
        if name == "chat.rs" || name == "design_rules.rs" {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") || line.contains("Spinner") {
                continue;
            }
            for capture in painter_font.captures_iter(line) {
                let size = &capture[1];
                if !TEXT_SCALE.contains(&size) {
                    found.push(format!("{}:{}: {}", path.display(), index + 1, &capture[0]));
                }
            }
            let Some(rest) = line.split(".size(").nth(1) else {
                continue;
            };
            let Some(value) = rest.split(')').next() else { continue };
            if value.contains("::") || value.contains('(') || value.is_empty() {
                continue;
            }
            if !TEXT_SCALE.contains(&value) {
                found.push(format!("{}:{}: .size({value})", path.display(), index + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "text sizes come from `ui::text`, not a one-off number (docs/design.md):\n{}",
        found.join("\n")
    );
}

#[test]
fn pages_use_the_shared_page_frame() {
    // A page that pads itself with its own margin drifts from the other pages; `page_frame` keeps
    // the cluster pages, Preferences and the catalog on one set of edges.
    let mut found = Vec::new();
    for (path, text) in sources() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "design_rules.rs" {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            // A CentralPanel whose frame sets its own inner margin is a page that pads itself.
            if line.contains("CentralPanel::default()") {
                let window: String = text.lines().skip(index).take(6).collect::<Vec<_>>().join(" ");
                if window.contains("inner_margin") && !window.contains("page_frame") {
                    found.push(format!("{}:{}", path.display(), index + 1));
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "page bodies take their padding from `ui::page_frame` (docs/design.md):\n{}",
        found.join("\n")
    );
}
