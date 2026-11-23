use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::{egui, font_files};
use skrifa::attribute::Style;
use skrifa::raw::{FileRef, TableProvider};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider, Tag};

struct Face {
    path: Arc<PathBuf>,
    index: u32,
    weight: f32,
    variable_weight: bool,
    monospace: bool,
}

fn catalog() -> &'static BTreeMap<String, Vec<Face>> {
    static FONTS: OnceLock<BTreeMap<String, Vec<Face>>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut files = font_files();
        if let Ok(listing) = std::process::Command::new("fc-list").args(["-f", "%{file}\n"]).output() {
            files.extend(String::from_utf8_lossy(&listing.stdout).lines().map(PathBuf::from));
        }
        files.sort();
        files.dedup();

        let mut families: BTreeMap<String, Vec<Face>> = BTreeMap::new();
        for path in files {
            if !path.extension().is_some_and(|ext| {
                ["ttf", "otf", "ttc", "otc"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
            }) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let count = match FileRef::new(&bytes) {
                Ok(FileRef::Font(_)) => 1,
                Ok(FileRef::Collection(collection)) => collection.len(),
                Err(_) => continue,
            };
            let path = Arc::new(path);
            for index in 0..count {
                let Ok(font) = FontRef::from_index(&bytes, index) else {
                    continue;
                };
                let attributes = font.attributes();
                if attributes.style != Style::Normal || font.charmap().map('A').is_none() {
                    continue;
                }
                let name = font
                    .localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME)
                    .english_or_first()
                    .or_else(|| font.localized_strings(StringId::FAMILY_NAME).english_or_first())
                    .map(|name| name.to_string());
                let Some(name) = name.filter(|name| !name.is_empty() && !name.starts_with('.')) else {
                    continue;
                };
                families.entry(name).or_default().push(Face {
                    path: path.clone(),
                    index,
                    weight: attributes.weight.value(),
                    variable_weight: font.axes().get_by_tag(Tag::new(b"wght")).is_some(),
                    monospace: font.post().is_ok_and(|post| post.is_fixed_pitch() != 0),
                });
            }
        }
        families
    })
}

pub(super) fn names(monospace: bool) -> Vec<String> {
    catalog()
        .iter()
        .filter(|(_, faces)| !monospace || faces.iter().any(|face| face.monospace))
        .map(|(name, _)| name.clone())
        .collect()
}

pub(super) fn load(name: &str, weight: f32, monospace: bool) -> Option<egui::FontData> {
    let face = catalog()
        .get(name)?
        .iter()
        .filter(|face| !monospace || face.monospace)
        .min_by(|left, right| {
            let distance = |face: &Face| {
                if face.variable_weight {
                    0.0
                } else {
                    (face.weight - weight).abs()
                }
            };
            distance(left).total_cmp(&distance(right))
        })?;
    let bytes = std::fs::read(face.path.as_ref()).ok()?;
    FontRef::from_index(&bytes, face.index).ok()?;
    let mut font = egui::FontData::from_owned(bytes);
    font.index = face.index;
    if face.variable_weight {
        font.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", weight)]);
    }
    Some(font)
}
