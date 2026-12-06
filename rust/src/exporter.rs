//! Offline, gapless mixdown of a whole playlist to 24-bit WAV or FLAC plus a `.cue` sheet.
//!
//! The export runs the exact renderer used for live playback (same bar overlaps, WSOLA tempo ramps,
//! EQ swaps, filter sweeps, crossfades and limiter), only faster than real time. FLAC frames are
//! encoded and written incrementally so memory use stays flat for hour-long mixes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use flacenc::source::Fill;

use crate::decoder::{decode_file, DecodedAudio, Layout};
use crate::mix::{Cursor, MixPlan, MixRenderer, RenderOutcome, TrackProvider};

/// Credit written into every exported mix (comment tag and cue sheet).
pub const CREDIT: &str = "Created using DJX - https://github.com/jeevansai-k/djx.git";

/// Optional tags for an exported mix. Empty strings are left out; the [`CREDIT`] line is always
/// appended under the comment.
#[derive(Debug, Clone, Default)]
pub struct MixTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub year: String,
    pub comment: String,
    /// JPEG/PNG artwork to embed.
    pub cover: Option<Vec<u8>>,
}

impl MixTags {
    pub fn comment_with_credit(&self) -> String {
        let c = self.comment.trim();
        if c.is_empty() { CREDIT.to_string() } else { format!("{c}\n{CREDIT}") }
    }
}

/// Write [`MixTags`] into a rendered WAV (ID3v2) or FLAC (Vorbis comments + picture).
pub fn write_tags(path: &Path, tags: &MixTags) -> Result<()> {
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::*;
    use lofty::tag::{ItemKey, Tag};

    let tagged = lofty::read_from_path(path).map_err(|e| anyhow!("read tags: {e}"))?;
    let mut tag = Tag::new(tagged.primary_tag_type());
    let set = |tag: &mut Tag, key: ItemKey, value: &str| {
        if !value.trim().is_empty() {
            tag.insert_text(key, value.trim().to_string());
        }
    };
    set(&mut tag, ItemKey::TrackTitle, &tags.title);
    set(&mut tag, ItemKey::TrackArtist, &tags.artist);
    set(&mut tag, ItemKey::AlbumTitle, &tags.album);
    set(&mut tag, ItemKey::Genre, &tags.genre);
    set(&mut tag, ItemKey::RecordingDate, &tags.year);
    tag.insert_text(ItemKey::Comment, tags.comment_with_credit());
    tag.insert_text(ItemKey::EncoderSoftware, CREDIT.to_string());
    if let Some(bytes) = &tags.cover {
        let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { MimeType::Png } else { MimeType::Jpeg };
        tag.push_picture(
            Picture::unchecked(bytes.clone()).pic_type(PictureType::CoverFront).mime_type(mime).build(),
        );
    }
    tag.save_to_path(path, WriteOptions::default()).map_err(|e| anyhow!("write tags: {e}"))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixFormat {
    Wav24,
    Flac24,
}

#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub audio_path: PathBuf,
    pub cue_path: PathBuf,
    pub duration_secs: f64,
    pub frames: u64,
}

/// Synchronous provider: decodes on demand and keeps only what the renderer still needs.
struct SyncProvider<'a> {
    plan: &'a MixPlan,
    rate: u32,
    cache: HashMap<usize, Arc<DecodedAudio>>,
    error: Option<String>,
}

impl TrackProvider for SyncProvider<'_> {
    fn audio(&mut self, index: usize) -> Option<Arc<DecodedAudio>> {
        if let Some(a) = self.cache.get(&index) {
            return Some(a.clone());
        }
        let track = self.plan.tracks.get(index)?;
        match decode_file(Path::new(&track.path), self.rate, Layout::Stereo) {
            Ok(a) => {
                let a = Arc::new(a);
                self.cache.insert(index, a.clone());
                Some(a)
            }
            Err(e) => {
                self.error = Some(format!("{}: {e}", track.path));
                None
            }
        }
    }

    fn want(&mut self, indices: &[usize]) {
        // Only keep tracks needed now; the next one is decoded when its overlap begins.
        self.cache.retain(|i, _| indices.contains(i));
    }
}

/// Destination writer for 24-bit stereo PCM.
enum Sink {
    Wav(hound::WavWriter<BufWriter<File>>),
    Flac(Box<FlacStream>),
}

impl Sink {
    fn write(&mut self, interleaved: &[i32]) -> Result<()> {
        match self {
            Sink::Wav(w) => {
                for &s in interleaved {
                    w.write_sample(s)?;
                }
                Ok(())
            }
            Sink::Flac(f) => f.write(interleaved),
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Sink::Wav(w) => Ok(w.finalize()?),
            Sink::Flac(f) => f.finish(),
        }
    }
}

const FLAC_BLOCK: usize = 4096;

/// Incremental FLAC writer: header placeholder, frames streamed to disk, STREAMINFO rewritten.
struct FlacStream {
    file: BufWriter<File>,
    config: flacenc::error::Verified<flacenc::config::Encoder>,
    info: flacenc::component::StreamInfo,
    framebuf: flacenc::source::FrameBuf,
    context: flacenc::source::Context,
    pending: Vec<i32>,
}

impl FlacStream {
    fn create(path: &Path, rate: u32) -> Result<Self> {
        let config = flacenc::config::Encoder::default()
            .into_verified()
            .map_err(|(_, e)| anyhow!("flac config: {e:?}"))?;
        let mut info = flacenc::component::StreamInfo::new(rate as usize, 2, 24).map_err(|e| anyhow!("{e:?}"))?;
        info.set_block_sizes(FLAC_BLOCK, FLAC_BLOCK).map_err(|e| anyhow!("{e:?}"))?;
        let mut file = BufWriter::new(File::create(path).with_context(|| format!("create {}", path.display()))?);
        Self::write_header(&mut file, &info)?;
        Ok(Self {
            file,
            config,
            info,
            framebuf: flacenc::source::FrameBuf::with_size(2, FLAC_BLOCK).map_err(|e| anyhow!("{e:?}"))?,
            context: flacenc::source::Context::new(24, 2),
            pending: Vec::with_capacity(FLAC_BLOCK * 2),
        })
    }

    fn write_header(w: &mut impl Write, info: &flacenc::component::StreamInfo) -> Result<()> {
        let header = flacenc::component::Stream::with_stream_info(info.clone());
        let mut sink = flacenc::bitsink::ByteSink::new();
        header.write(&mut sink).map_err(|e| anyhow!("flac header: {e:?}"))?;
        w.write_all(sink.as_slice())?;
        Ok(())
    }

    fn encode_block(&mut self, block: &[i32]) -> Result<()> {
        self.framebuf.fill_interleaved(block).map_err(|e| anyhow!("{e:?}"))?;
        self.context.fill_interleaved(block).map_err(|e| anyhow!("{e:?}"))?;
        let number = self.context.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.framebuf, number, &self.info)
            .map_err(|e| anyhow!("flac encode: {e:?}"))?;
        self.info.update_frame_info(&frame);
        let mut sink = flacenc::bitsink::ByteSink::new();
        frame.write(&mut sink).map_err(|e| anyhow!("flac frame: {e:?}"))?;
        self.file.write_all(sink.as_slice())?;
        Ok(())
    }

    fn write(&mut self, interleaved: &[i32]) -> Result<()> {
        self.pending.extend_from_slice(interleaved);
        while self.pending.len() >= FLAC_BLOCK * 2 {
            let block: Vec<i32> = self.pending.drain(..FLAC_BLOCK * 2).collect();
            self.encode_block(&block)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        if !self.pending.is_empty() {
            let block = std::mem::take(&mut self.pending);
            self.encode_block(&block)?;
        }
        self.info.set_md5_digest(&self.context.md5_digest());
        self.info.set_total_samples(self.context.total_samples());
        // update_frame_info() folds the short final block into min_block_size; the FLAC spec
        // excludes the last block, and strict decoders reject the stream otherwise.
        self.info.set_block_sizes(FLAC_BLOCK, FLAC_BLOCK).map_err(|e| anyhow!("{e:?}"))?;
        let mut file = self.file.into_inner().map_err(|e| anyhow!("flush: {e}"))?;
        file.seek(SeekFrom::Start(0))?;
        Self::write_header(&mut file, &self.info)?;
        file.sync_all().ok();
        Ok(())
    }
}

/// 24-bit quantisation with TPDF dither.
struct Quantizer {
    rng: u32,
}

impl Quantizer {
    fn next(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        self.rng as f32 / u32::MAX as f32
    }

    fn convert(&mut self, x: f32) -> i32 {
        const FULL: f32 = 8_388_607.0;
        let dither = self.next() - self.next();
        ((x.clamp(-1.0, 1.0) * FULL + dither).round() as i32).clamp(-8_388_608, 8_388_607)
    }
}

fn cue_time(secs: f64) -> String {
    let frames_total = (secs.max(0.0) * 75.0).round() as u64;
    let (m, rem) = (frames_total / (75 * 60), frames_total % (75 * 60));
    format!("{:02}:{:02}:{:02}", m, rem / 75, rem % 75)
}

fn cue_text(s: &str) -> String {
    s.replace('"', "'").replace(['\r', '\n'], " ")
}

/// Build a cue sheet for the mix file.
pub fn cue_sheet(plan: &MixPlan, title: &str, performer: &str, audio_file_name: &str) -> String {
    let mut out = String::new();
    out.push_str("REM GENRE \"DJ Mix\"\n");
    out.push_str(&format!("REM COMMENT \"{}\"\n", cue_text(CREDIT)));
    out.push_str(&format!("PERFORMER \"{}\"\n", cue_text(if performer.trim().is_empty() { "DJX" } else { performer })));
    out.push_str(&format!("TITLE \"{}\"\n", cue_text(title)));
    out.push_str(&format!("FILE \"{}\" WAVE\n", cue_text(audio_file_name)));
    for (i, (track, start)) in plan.tracks.iter().zip(plan.track_start_times()).enumerate() {
        out.push_str(&format!("  TRACK {:02} AUDIO\n", i + 1));
        out.push_str(&format!("    TITLE \"{}\"\n", cue_text(&track.title)));
        out.push_str(&format!("    PERFORMER \"{}\"\n", cue_text(&track.artist)));
        out.push_str(&format!("    INDEX 01 {}\n", cue_time(start)));
    }
    out
}

/// Render `plan` to `out_path`. `progress(fraction)` is called periodically; returning `false`
/// cancels the export (partial files are removed).
pub fn export_mix(
    plan: Arc<MixPlan>,
    out_path: &Path,
    format: MixFormat,
    sample_rate: u32,
    tags: &MixTags,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<ExportOutcome> {
    if plan.tracks.is_empty() {
        bail!("playlist is empty");
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut sink = match format {
        MixFormat::Wav24 => {
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate,
                bits_per_sample: 24,
                sample_format: hound::SampleFormat::Int,
            };
            Sink::Wav(hound::WavWriter::create(out_path, spec).with_context(|| format!("create {}", out_path.display()))?)
        }
        MixFormat::Flac24 => Sink::Flac(Box::new(FlacStream::create(out_path, sample_rate)?)),
    };

    let total = plan.total_duration().max(1e-6);
    let mut renderer = MixRenderer::new(sample_rate, plan.clone(), Cursor { segment: 0, local: 0.0 }, false);
    let mut provider = SyncProvider { plan: &plan, rate: sample_rate, cache: HashMap::new(), error: None };
    let mut buf = vec![0f32; renderer.chunk_frames() * 2];
    let mut ints: Vec<i32> = Vec::with_capacity(buf.len());
    let mut q = Quantizer { rng: 0x9e37_79b9 };
    let mut skip = renderer.limiter_latency() as u64;
    let mut frames: u64 = 0;
    let mut chunks = 0u64;

    let result: Result<()> = (|| {
        loop {
            match renderer.render(&mut provider, &mut buf) {
                RenderOutcome::Rendered => {}
                RenderOutcome::Finished => break,
                RenderOutcome::Buffering => {
                    bail!(provider.error.clone().unwrap_or_else(|| "track could not be decoded".into()))
                }
            }
            ints.clear();
            for pair in buf.as_chunks::<2>().0 {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                ints.push(q.convert(pair[0]));
                ints.push(q.convert(pair[1]));
            }
            frames += (ints.len() / 2) as u64;
            sink.write(&ints)?;
            chunks += 1;
            if chunks.is_multiple_of(64) {
                let done = frames as f64 / sample_rate as f64 / total;
                if !progress(done.min(0.999)) {
                    bail!("export cancelled");
                }
            }
        }
        let tail = renderer.drain_limiter();
        let tail_ints: Vec<i32> = tail.iter().map(|&x| q.convert(x)).collect();
        frames += (tail_ints.len() / 2) as u64;
        sink.write(&tail_ints)?;
        Ok(())
    })();

    if let Err(e) = result {
        drop(sink);
        let _ = std::fs::remove_file(out_path);
        return Err(e);
    }
    sink.finish()?;
    write_tags(out_path, tags)?;

    let cue_path = out_path.with_extension("cue");
    let file_name = out_path.file_name().and_then(|n| n.to_str()).unwrap_or("mix.wav");
    let title = if tags.title.trim().is_empty() { "DJX Mix" } else { tags.title.trim() };
    std::fs::write(&cue_path, cue_sheet(&plan, title, &tags.artist, file_name))?;
    progress(1.0);
    Ok(ExportOutcome {
        audio_path: out_path.to_path_buf(),
        cue_path,
        duration_secs: frames as f64 / sample_rate as f64,
        frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::TransitionPreset;
    use crate::mix::tests::{plan_track, timing};
    use crate::mix::build_spec;

    fn write_tone(path: &Path, freq: f32, rate: u32, secs: f32) {
        let spec = hound::WavSpec { channels: 2, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..(rate as f32 * secs) as usize {
            let v = (0.4 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin() * 32767.0) as i32;
            w.write_sample(v).unwrap();
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
    }

    fn plan_for(dir: &Path) -> Arc<MixPlan> {
        let rate = 22_050;
        let mut tracks = Vec::new();
        for (i, (freq, bpm)) in [(220.0, 120.0), (330.0, 123.0), (440.0, 125.0)].iter().enumerate() {
            let p = dir.join(format!("t{i}.wav"));
            write_tone(&p, *freq, rate, 30.0);
            let mut t = plan_track(i as i64, timing(*bpm, 30.0, "8A"));
            t.path = p.to_string_lossy().into_owned();
            tracks.push(t);
        }
        let specs = vec![
            build_spec(TransitionPreset::Auto, &tracks[0].timing, &tracks[1].timing, 4, 0),
            build_spec(TransitionPreset::Rise, &tracks[1].timing, &tracks[2].timing, 2, 0),
        ];
        Arc::new(MixPlan::playlist(tracks, specs))
    }

    #[test]
    fn exports_wav_and_flac_with_cue() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(dir.path());
        let expected = plan.total_duration();
        for (format, name) in [(MixFormat::Wav24, "mix.wav"), (MixFormat::Flac24, "mix.flac")] {
            let out = dir.path().join(name);
            let mut last = 0.0;
            let tags = MixTags {
                title: "Test Mix".into(),
                artist: "DJ Test".into(),
                comment: "Warm-up set".into(),
                year: "2026".into(),
                cover: Some(crate::metadata::mosaic_jpeg(&[], 64).unwrap_or_else(|| {
                    let mut v = Vec::new();
                    image::RgbImage::from_pixel(32, 32, image::Rgb([200, 30, 30]))
                        .write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut v))
                        .unwrap();
                    v
                })),
                ..Default::default()
            };
            let res = export_mix(plan.clone(), &out, format, 22_050, &tags, |p| {
                assert!(p >= last);
                last = p;
                true
            })
            .unwrap();
            assert!((res.duration_secs - expected).abs() < 0.05, "{} vs {expected}", res.duration_secs);
            assert_eq!(last, 1.0);
            let decoded = decode_file(&out, 22_050, Layout::Stereo).unwrap();
            // Decoded natively by Symphonia (not via the ffmpeg fallback).
            assert_eq!(decoded.codec, if format == MixFormat::Wav24 { "PCM" } else { "FLAC" });
            assert_eq!(decoded.frames() as u64, res.frames);
            let rms = (decoded.samples.iter().map(|v| v * v).sum::<f32>() / decoded.samples.len() as f32).sqrt();
            assert!(rms > 0.05, "mix is silent");
            let peak = decoded.samples.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak < 1.0);
            let cue = std::fs::read_to_string(&res.cue_path).unwrap();
            assert!(cue.contains(&format!("FILE \"{name}\" WAVE")));
            assert_eq!(cue.matches("TRACK ").count(), 3);
            assert!(cue.contains("INDEX 01 00:00:00"));
            assert!(cue.contains(CREDIT));
            // Tags: user fields plus the credit line under the comment, and embedded artwork.
            use lofty::prelude::*;
            let tagged = lofty::read_from_path(&out).unwrap();
            let tag = tagged.primary_tag().expect("tag written");
            assert_eq!(tag.title().as_deref(), Some("Test Mix"));
            assert_eq!(tag.artist().as_deref(), Some("DJ Test"));
            let comment = tag.comment().unwrap().to_string();
            assert!(comment.starts_with("Warm-up set") && comment.ends_with(CREDIT), "{comment}");
            assert_eq!(tag.pictures().len(), 1);
        }
        let reader = hound::WavReader::open(dir.path().join("mix.wav")).unwrap();
        assert_eq!(reader.spec().bits_per_sample, 24);
    }

    #[test]
    fn export_can_be_cancelled_and_reports_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(dir.path());
        let out = dir.path().join("cancel.wav");
        let err = export_mix(plan.clone(), &out, MixFormat::Wav24, 22_050, &MixTags::default(), |_| false).unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!(!out.exists());

        let mut broken = (*plan).clone();
        broken.tracks[1].path = "/nope/missing.wav".into();
        let err = export_mix(Arc::new(broken), &out, MixFormat::Wav24, 22_050, &MixTags::default(), |_| true).unwrap_err();
        assert!(err.to_string().contains("missing.wav"), "{err}");
    }

    #[test]
    fn cue_time_format() {
        assert_eq!(cue_time(0.0), "00:00:00");
        assert_eq!(cue_time(61.5), "01:01:38");
        assert_eq!(cue_time(3725.0), "62:05:00");
    }
}
