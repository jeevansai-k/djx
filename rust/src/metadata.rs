//! Tag and embedded cover-art extraction (lofty), with square JPEG thumbnails cached on disk.

use lofty::file::FileType;
use lofty::picture::PictureType;
use lofty::prelude::*;
use std::path::{Path, PathBuf};

pub const COVER_SIZE: u32 = 320;

#[derive(Debug, Clone, Default)]
pub struct TrackMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub cover_path: Option<String>,
}

fn file_stem_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.replace('_', " "))
        .unwrap_or_else(|| "Unknown".into())
}

/// "Artist - Title" file names are common for untagged files.
fn split_artist_title(stem: &str) -> Option<(String, String)> {
    let (a, t) = stem.split_once(" - ")?;
    let (a, t) = (a.trim(), t.trim());
    if a.is_empty() || t.is_empty() {
        return None;
    }
    Some((a.to_string(), t.to_string()))
}

fn codec_label(ft: FileType, path: &Path) -> String {
    match ft {
        FileType::Aac => "AAC".into(),
        FileType::Aiff => "AIFF".into(),
        FileType::Flac => "FLAC".into(),
        FileType::Mpeg => "MP3".into(),
        FileType::Mp4 => {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "alac" { "ALAC".into() } else { "M4A".into() }
        }
        FileType::Opus => "Opus".into(),
        FileType::Vorbis => "Vorbis".into(),
        FileType::Wav => "WAV".into(),
        other => format!("{other:?}").to_ascii_uppercase(),
    }
}

/// FNV-1a 64-bit, used to deduplicate identical artwork across an album.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Decode, centre-crop, resize and store artwork as a square JPEG; returns the cached path.
pub fn store_cover(image_bytes: &[u8], covers_dir: &Path) -> Option<PathBuf> {
    store_square_jpeg(image_bytes, covers_dir, COVER_SIZE, "")
}

/// Like [`store_cover`] with an explicit edge length and file-name prefix.
pub fn store_square_jpeg(image_bytes: &[u8], covers_dir: &Path, edge: u32, prefix: &str) -> Option<PathBuf> {
    let name = format!("{prefix}{:016x}-{edge}.jpg", fnv1a(image_bytes));
    let out = covers_dir.join(name);
    if out.is_file() {
        return Some(out);
    }
    let img = image::load_from_memory(image_bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let size = edge.min(side.max(64));
    let resized = image::imageops::resize(&cropped.to_rgb8(), size, size, image::imageops::FilterType::Triangle);
    std::fs::create_dir_all(covers_dir).ok()?;
    let tmp = out.with_extension("jpg.part");
    let file = std::fs::File::create(&tmp).ok()?;
    let mut writer = std::io::BufWriter::new(file);
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 88);
    resized.write_with_encoder(encoder).ok()?;
    drop(writer);
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}

/// Playlist artwork from its first songs: 1 cover fills the tile, 2 split it, 3 are one large +
/// two small, 4 make a 2x2 grid. Songs without art get a dark tile. JPEG bytes, `None` when no
/// song has art.
pub fn mosaic_jpeg(covers: &[Option<String>], edge: u32) -> Option<Vec<u8>> {
    let covers = &covers[..covers.len().min(4)];
    if covers.iter().all(|c| c.is_none()) {
        return None;
    }
    let mut canvas = image::RgbImage::from_pixel(edge, edge, image::Rgb([0x1B, 0x1E, 0x26]));
    let half = edge / 2;
    let rects: Vec<(u32, u32, u32, u32)> = match covers.len() {
        1 => vec![(0, 0, edge, edge)],
        2 => vec![(0, 0, half, edge), (half, 0, edge - half, edge)],
        3 => vec![(0, 0, half, edge), (half, 0, edge - half, half), (half, half, edge - half, edge - half)],
        _ => vec![(0, 0, half, half), (half, 0, edge - half, half), (0, half, half, edge - half), (half, half, edge - half, edge - half)],
    };
    for (cover, &(x, y, w, h)) in covers.iter().zip(&rects) {
        let Some(path) = cover else { continue };
        let Ok(img) = image::open(path) else { continue };
        // Centre-crop to the tile's aspect ratio, then scale into it.
        let (iw, ih) = (img.width(), img.height());
        let target = w as f64 / h as f64;
        let (cw, ch) = if iw as f64 / ih as f64 > target {
            ((ih as f64 * target) as u32, ih)
        } else {
            (iw, (iw as f64 / target) as u32)
        };
        let crop = img.crop_imm((iw - cw) / 2, (ih - ch) / 2, cw.max(1), ch.max(1));
        let tile = image::imageops::resize(&crop.to_rgb8(), w, h, image::imageops::FilterType::Triangle);
        image::imageops::replace(&mut canvas, &tile, x as i64, y as i64);
    }
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
    canvas.write_with_encoder(encoder).ok()?;
    Some(out)
}

/// Folder artwork (cover.jpg, folder.png, ...) for files without embedded pictures.
fn folder_cover(path: &Path) -> Option<Vec<u8>> {
    let dir = path.parent()?;
    const NAMES: &[&str] = &["cover", "folder", "front", "album", "albumart", "artwork"];
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        if NAMES.contains(&stem.as_str()) && matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            return std::fs::read(&p).ok();
        }
    }
    None
}

/// Read tags/properties. Never fails: missing tags fall back to the file name.
pub fn read_metadata(path: &Path, covers_dir: &Path) -> TrackMetadata {
    let stem = file_stem_title(path);
    let mut meta = TrackMetadata { title: stem.clone(), ..Default::default() };
    if let Some((a, t)) = split_artist_title(&stem) {
        meta.artist = a;
        meta.title = t;
    }
    let mut cover_bytes: Option<Vec<u8>> = None;

    match lofty::read_from_path(path) {
        Ok(tagged) => {
            let props = tagged.properties();
            meta.duration_secs = props.duration().as_secs_f64();
            meta.bitrate_kbps = props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0);
            meta.sample_rate = props.sample_rate().unwrap_or(0);
            meta.channels = props.channels().unwrap_or(0) as u32;
            meta.codec = codec_label(tagged.file_type(), path);

            let tags: Vec<&lofty::tag::Tag> = tagged.primary_tag().into_iter().chain(tagged.tags().iter()).collect();
            for tag in &tags {
                if let Some(t) = tag.title() {
                    if !t.trim().is_empty() {
                        meta.title = t.trim().to_string();
                        break;
                    }
                }
            }
            for tag in &tags {
                if let Some(a) = tag.artist() {
                    if !a.trim().is_empty() {
                        meta.artist = a.trim().to_string();
                        break;
                    }
                }
            }
            for tag in &tags {
                if let Some(a) = tag.album() {
                    if !a.trim().is_empty() {
                        meta.album = a.trim().to_string();
                        break;
                    }
                }
            }
            'pics: for tag in &tags {
                let pics = tag.pictures();
                if let Some(front) = pics.iter().find(|p| p.pic_type() == PictureType::CoverFront) {
                    cover_bytes = Some(front.data().to_vec());
                    break 'pics;
                }
                if let Some(first) = pics.first() {
                    cover_bytes = Some(first.data().to_vec());
                    break 'pics;
                }
            }
        }
        Err(_) => {
            meta.codec = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase();
            meta.duration_secs = crate::decoder::probe_duration(path).unwrap_or(0.0);
        }
    }

    if cover_bytes.is_none() {
        cover_bytes = folder_cover(path);
    }
    if let Some(bytes) = cover_bytes {
        meta.cover_path = store_cover(&bytes, covers_dir).map(|p| p.to_string_lossy().into_owned());
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_filename_and_reads_wav_properties() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("Some Artist - Night_Drive.wav");
        let tone = crate::decoder::tests::sine(220.0, 44_100, 1.0, 0.3);
        crate::decoder::tests::write_wav(&p, &tone, 44_100, 16, 2);
        let m = read_metadata(&p, &dir.path().join("covers"));
        assert_eq!(m.artist, "Some Artist");
        assert_eq!(m.title, "Night Drive");
        assert_eq!(m.sample_rate, 44_100);
        assert_eq!(m.channels, 2);
        assert!((m.duration_secs - 1.0).abs() < 0.01);
        assert_eq!(m.codec, "WAV");
    }

    #[test]
    fn mosaic_lays_out_one_to_four_covers() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for (i, colour) in [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]].iter().enumerate() {
            let p = dir.path().join(format!("{i}.png"));
            image::RgbImage::from_pixel(64, 64, image::Rgb(*colour)).save(&p).unwrap();
            paths.push(Some(p.to_string_lossy().into_owned()));
        }
        let px = |bytes: &[u8], x: u32, y: u32| image::load_from_memory(bytes).unwrap().to_rgb8().get_pixel(x, y).0;
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() < 40);
        let four = mosaic_jpeg(&paths, 200).unwrap();
        assert!(near(px(&four, 50, 50), [255, 0, 0]) && near(px(&four, 150, 150), [255, 255, 0]));
        let three = mosaic_jpeg(&paths[..3], 200).unwrap();
        assert!(near(px(&three, 50, 150), [255, 0, 0]), "first cover fills the left half");
        assert!(near(px(&three, 150, 150), [0, 0, 255]));
        let one = mosaic_jpeg(&paths[..1], 200).unwrap();
        assert!(near(px(&one, 190, 190), [255, 0, 0]));
        assert!(mosaic_jpeg(&[None, None], 200).is_none());
    }

    #[test]
    fn stores_square_cover_thumbnail_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut img = image::RgbImage::new(640, 400);
        for (x, _y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([(x % 256) as u8, 40, 200]);
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let covers = dir.path().join("covers");
        let a = store_cover(&png, &covers).unwrap();
        let b = store_cover(&png, &covers).unwrap();
        assert_eq!(a, b);
        let thumb = image::open(&a).unwrap();
        assert_eq!(thumb.width(), thumb.height());
        assert_eq!(thumb.width(), COVER_SIZE);
    }
}
