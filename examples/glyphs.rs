//! Lists non-ASCII characters used in the UI sources that egui's bundled fonts cannot draw.
fn main() {
    let ctx = eframe::egui::Context::default();
    let mut out = ctx.run_ui(Default::default(), |_| {});
    out.textures_delta.clear();
    let mut chars = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir("src/ui")
        .unwrap()
        .chain(std::fs::read_dir("src/k8s").unwrap())
        .chain(std::fs::read_dir("src").unwrap())
        .filter(|e| e.as_ref().unwrap().path().is_file())
    {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        chars.extend(text.chars().filter(|c| !c.is_ascii()));
    }
    if let Some(extra) = std::env::args().nth(1) {
        chars = extra.chars().collect();
    }
    let font = eframe::egui::FontId::proportional(14.0);
    let missing: String = ctx.fonts_mut(|f| chars.iter().filter(|c| !f.has_glyph(&font, **c)).collect());
    println!("missing: {missing}");
}
