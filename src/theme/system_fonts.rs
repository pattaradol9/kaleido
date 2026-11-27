use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::{egui, font_files};
use skrifa::attribute::Style;
use skrifa::raw::{FileRef, TableProvider};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider, Tag};

#[derive(Clone)]
struct Face {
    path: Arc<PathBuf>,
    index: u32,
    weight: f32,
    variable_weight: bool,
    monospace: bool,
}

static FONTS: OnceLock<BTreeMap<String, Vec<Face>>> = OnceLock::new();

/// Every installed font, read once: only where fontconfig can't be asked for a family by name
/// (Windows and macOS), on the first lookup of a font that isn't bundled.
fn catalog() -> &'static BTreeMap<String, Vec<Face>> {
    FONTS.get_or_init(|| {
        let mut families: BTreeMap<String, Vec<Face>> = BTreeMap::new();
        for path in font_files().into_iter().filter(|path| is_font_file(path)) {
            for (name, face) in faces(&path, None) {
                families.entry(name).or_default().push(face);
            }
        }
        families
    })
}

fn is_font_file(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["ttf", "otf", "ttc", "otc"]
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
    })
}

/// The upright faces in the font file at `path` that have Latin letters, with their family names;
/// in a collection, only the face at `only` when given.
fn faces(path: &std::path::Path, only: Option<u32>) -> Vec<(String, Face)> {
    let Ok(bytes) = read_tables(path) else {
        return Vec::new();
    };
    let count = match FileRef::new(&bytes) {
        Ok(FileRef::Font(_)) => 1,
        Ok(FileRef::Collection(collection)) => collection.len(),
        Err(_) => return Vec::new(),
    };
    let path = Arc::new(path.to_path_buf());
    let mut found = Vec::new();
    for index in (0..count).filter(|index| only.is_none_or(|only| only == *index)) {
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
        found.push((
            name,
            Face {
                path: path.clone(),
                index,
                weight: attributes.weight.value(),
                variable_weight: font.axes().get_by_tag(Tag::new(b"wght")).is_some(),
                monospace: font.post().is_ok_and(|post| post.is_fixed_pitch() != 0),
            },
        ));
    }
    found
}

/// The faces of the installed family `name`, matched without regard to case. fontconfig names
/// the files where it has them, so only those are read; elsewhere, the catalog.
fn family(name: &str) -> Arc<Vec<Face>> {
    static FOUND: std::sync::Mutex<BTreeMap<String, Arc<Vec<Face>>>> = std::sync::Mutex::new(BTreeMap::new());
    let key = name.to_lowercase();
    if let Some(found) = FOUND.lock().expect("font lookups").get(&key) {
        return found.clone();
    }
    let found = Arc::new(match fontconfig_family(name) {
        Some(faces) => faces,
        None => catalog()
            .iter()
            .find(|(family, _)| family.to_lowercase() == key)
            .map(|(_, faces)| faces.clone())
            .unwrap_or_default(),
    });
    FOUND.lock().expect("font lookups").insert(key, found.clone());
    found
}

/// The faces fontconfig has for the family `name`, or `None` where there is no fontconfig.
fn fontconfig_family(name: &str) -> Option<Vec<Face>> {
    // Characters with a meaning in a fontconfig pattern are escaped to stand for themselves.
    let mut pattern = String::from(":family=");
    for c in name.chars() {
        if matches!(c, '\\' | '-' | ':' | ',' | '=') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    let output = std::process::Command::new("fc-list")
        .args(["-f", "%{file}\t%{index}\n", &pattern])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let (file, index) = line.split_once('\t').unwrap_or((line, "0"));
        let path = PathBuf::from(file);
        if is_font_file(&path) {
            found.extend(
                faces(&path, index.trim().parse().ok())
                    .into_iter()
                    .map(|(_, face)| face),
            );
        }
    }
    Some(found)
}

/// Tables the catalog reads: names, weight and style, the character map, fixed pitch, axes.
const CATALOG_TABLES: [&[u8; 4]; 9] = [
    b"name", b"OS/2", b"head", b"hhea", b"maxp", b"cmap", b"post", b"fvar", b"STAT",
];

/// Reads a font file for the catalog: the font headers and the tables in [`CATALOG_TABLES`] at
/// their places in a zero-filled buffer of the file's size, leaving out the outlines that make up
/// most of the file. Small files, and anything the headers don't explain, are read whole.
fn read_tables(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};

    const WHOLE_BELOW: u64 = 256 * 1024;
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len < WHOLE_BELOW || len > u64::from(u32::MAX) {
        return std::fs::read(path);
    }
    // Zeroed allocations of this size come straight from the OS and cost nothing until written.
    let mut buf = vec![0u8; len as usize];
    let fill = |file: &mut std::fs::File, buf: &mut [u8], offset: u64, size: u64| -> std::io::Result<bool> {
        let Some(end) = offset.checked_add(size).filter(|end| *end <= len) else {
            return Ok(false);
        };
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf[offset as usize..end as usize])?;
        Ok(true)
    };
    let be32 = |b: &[u8], at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let be16 = |b: &[u8], at: usize| u16::from_be_bytes([b[at], b[at + 1]]);

    fill(&mut file, &mut buf, 0, 12)?;
    let directories: Vec<u64> = if &buf[..4] == b"ttcf" {
        let count = u64::from(be32(&buf, 8)).min(1024);
        if !fill(&mut file, &mut buf, 12, count * 4)? {
            return std::fs::read(path);
        }
        (0..count as usize).map(|i| u64::from(be32(&buf, 12 + i * 4))).collect()
    } else {
        vec![0]
    };
    for directory in directories {
        if !fill(&mut file, &mut buf, directory, 12)? {
            return std::fs::read(path);
        }
        let tables = u64::from(be16(&buf, directory as usize + 4));
        let records = directory + 12;
        if !fill(&mut file, &mut buf, records, tables * 16)? {
            return std::fs::read(path);
        }
        for i in 0..tables as usize {
            let record = records as usize + i * 16;
            if !CATALOG_TABLES.iter().any(|tag| buf[record..record + 4] == tag[..]) {
                continue;
            }
            let (offset, size) = (u64::from(be32(&buf, record + 8)), u64::from(be32(&buf, record + 12)));
            if !fill(&mut file, &mut buf, offset, size)? {
                return std::fs::read(path);
            }
        }
    }
    Ok(buf)
}

/// Whether a font of the family `name` is installed.
pub(super) fn installed(name: &str) -> bool {
    !family(name).is_empty()
}

pub(super) fn load(name: &str, weight: f32, monospace: bool) -> Option<egui::FontData> {
    let faces = family(name);
    // A terminal prefers the family's fixed-pitch faces, but takes the others when it has none:
    // not every monospace font says so.
    let any_monospace = monospace && faces.iter().any(|face| face.monospace);
    let face = faces
        .iter()
        .filter(|face| !any_monospace || face.monospace)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The catalog sees the same family, weight, style and pitch whether a font file is read whole
    /// or only its catalog tables are.
    #[test]
    fn table_reads_describe_fonts_like_whole_reads() {
        let mut files = font_files();
        if let Ok(listing) = std::process::Command::new("fc-list").args(["-f", "%{file}\n"]).output() {
            files.extend(String::from_utf8_lossy(&listing.stdout).lines().map(PathBuf::from));
        }
        files.retain(|path| {
            path.extension().is_some_and(|ext| {
                ["ttf", "otf", "ttc", "otc"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
            })
        });
        files.sort();
        files.dedup();
        let describe = |bytes: &[u8]| -> Vec<String> {
            let count = match FileRef::new(bytes) {
                Ok(FileRef::Font(_)) => 1,
                Ok(FileRef::Collection(collection)) => collection.len(),
                Err(_) => return Vec::new(),
            };
            (0..count)
                .filter_map(|index| FontRef::from_index(bytes, index).ok())
                .map(|font| {
                    let attributes = font.attributes();
                    format!(
                        "{:?} {:?} {} {:?} {} {}",
                        font.localized_strings(StringId::FAMILY_NAME)
                            .english_or_first()
                            .map(|n| n.to_string()),
                        attributes.style,
                        attributes.weight.value(),
                        font.charmap().map('A'),
                        font.axes().get_by_tag(Tag::new(b"wght")).is_some(),
                        font.post().is_ok_and(|post| post.is_fixed_pitch() != 0),
                    )
                })
                .collect()
        };
        for path in files.iter().take(400) {
            let Ok(whole) = std::fs::read(path) else { continue };
            let tables = read_tables(path).expect("a readable font reads by tables");
            assert_eq!(describe(&tables), describe(&whole), "{}", path.display());
        }
    }
}
