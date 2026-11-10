//! Cluster pictures: an uploaded image is scaled down and kept as a PNG in the settings folder,
//! so the settings file only names it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use eframe::egui::ColorImage;

use crate::settings::Settings;

/// Pictures are stored at this size, which is more than any avatar shows.
const SIZE: u32 = 128;

pub fn dir() -> PathBuf {
    Settings::dir().join("icons")
}

/// The stored picture `file`. Only its last component counts, so a name read from the settings
/// file can't reach outside the icons folder (and `remove` can't delete anything else).
pub fn path(file: &str) -> PathBuf {
    let name = Path::new(file).file_name().unwrap_or_default();
    dir().join(name)
}

/// The stored file for a cluster id. FNV-1a, not `DefaultHasher`, so the name stays the same
/// across Rust versions.
pub fn file_name(id: &str) -> String {
    let hash = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}.png")
}

/// Decodes `source`, scales it down, and stores it for cluster `id`. Returns the stored file name.
pub fn import(id: &str, source: &Path) -> Result<String> {
    let thumb = image::open(source)?.thumbnail(SIZE, SIZE);
    std::fs::create_dir_all(dir())?;
    let file = file_name(id);
    thumb.save_with_format(path(&file), image::ImageFormat::Png)?;
    Ok(file)
}

pub fn remove(file: &str) {
    let _ = std::fs::remove_file(path(file));
}

/// Decodes a stored picture for drawing. `None` when the file is missing or unreadable.
pub fn load(file: &str) -> Option<ColorImage> {
    let rgba = image::open(path(file)).ok()?.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}
