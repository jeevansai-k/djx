//! Offline, gapless mixdown of a whole playlist to 24-bit WAV/FLAC, MP3 or Opus plus a `.cue`
//! sheet, optionally normalised to streaming loudness (−14 LUFS, EBU R128).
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
    /// MP3, 320 kbps CBR (LAME) with a LAME/Info header for gapless playback.
    Mp3,
    /// Ogg Opus, 160 kbps VBR, always 48 kHz.
    Opus,
}

impl MixFormat {
    pub fn extension(self) -> &'static str {
        match self {
            MixFormat::Wav24 => "wav",
            MixFormat::Flac24 => "flac",
            MixFormat::Mp3 => "mp3",
            MixFormat::Opus => "opus",
        }
    }

    /// The sample rate actually written for a requested one.
    pub fn sample_rate(self, requested: u32) -> u32 {
        match self {
            MixFormat::Opus => 48_000,
            MixFormat::Mp3 => {
                if requested == 48_000 {
                    48_000
                } else {
                    44_100
                }
            }
            _ => requested,
        }
    }

    fn cue_file_type(self) -> &'static str {
        if self == MixFormat::Mp3 { "MP3" } else { "WAVE" }
    }
}

pub const MP3_KBPS: u32 = 320;
pub const OPUS_BITRATE: i32 = 160_000;

/// Streaming loudness target (Spotify, YouTube, Apple Music and Tidal play around −14 LUFS).
pub const TARGET_LUFS: f64 = -14.0;
/// Normalising never raises the true peak above this (dBTP), so lossy encoding does not clip.
pub const TRUE_PEAK_CEILING_DB: f64 = -1.0;

#[derive(Debug, Clone, Copy)]
pub struct ExportOptions {
    pub format: MixFormat,
    /// Requested rate (see [`MixFormat::sample_rate`]).
    pub sample_rate: u32,
    /// Two passes: measure the mix (EBU R128), then render it at [`TARGET_LUFS`].
    pub normalize: bool,
}

#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub audio_path: PathBuf,
    pub cue_path: PathBuf,
    pub duration_secs: f64,
    pub frames: u64,
    pub sample_rate: u32,
    /// Integrated loudness of the written file (LUFS), when it could be measured.
    pub loudness_lufs: Option<f64>,
    /// Gain applied by normalising (dB; 0 when off).
    pub gain_db: f64,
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

/// Destination encoder; takes interleaved stereo floats in −1..1.
enum Sink {
    Wav(hound::WavWriter<BufWriter<File>>, Quantizer, Vec<i32>),
    Flac(Box<FlacStream>, Quantizer, Vec<i32>),
    Mp3(Box<Mp3Stream>),
    Opus(Box<OpusStream>),
}

impl Sink {
    fn create(format: MixFormat, path: &Path, rate: u32) -> Result<Self> {
        let q = || Quantizer { rng: 0x9e37_79b9 };
        Ok(match format {
            MixFormat::Wav24 => {
                let spec = hound::WavSpec { channels: 2, sample_rate: rate, bits_per_sample: 24, sample_format: hound::SampleFormat::Int };
                let w = hound::WavWriter::create(path, spec).with_context(|| format!("create {}", path.display()))?;
                Sink::Wav(w, q(), Vec::new())
            }
            MixFormat::Flac24 => Sink::Flac(Box::new(FlacStream::create(path, rate)?), q(), Vec::new()),
            MixFormat::Mp3 => Sink::Mp3(Box::new(Mp3Stream::create(path, rate)?)),
            MixFormat::Opus => Sink::Opus(Box::new(OpusStream::create(path)?)),
        })
    }

    fn write(&mut self, interleaved: &[f32]) -> Result<()> {
        match self {
            Sink::Wav(w, q, ints) => {
                ints.clear();
                ints.extend(interleaved.iter().map(|&x| q.convert(x)));
                for &s in ints.iter() {
                    w.write_sample(s)?;
                }
                Ok(())
            }
            Sink::Flac(f, q, ints) => {
                ints.clear();
                ints.extend(interleaved.iter().map(|&x| q.convert(x)));
                f.write(ints)
            }
            Sink::Mp3(m) => m.write(interleaved),
            Sink::Opus(o) => o.write(interleaved),
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Sink::Wav(w, ..) => Ok(w.finalize()?),
            Sink::Flac(f, ..) => f.finish(),
            Sink::Mp3(m) => m.finish(),
            Sink::Opus(o) => o.finish(),
        }
    }
}

/// LAME MP3 writer. The first frame is LAME's Info/LAME header placeholder, rewritten at the
/// end with the encoder delay and padding so players can play the mix gaplessly.
struct Mp3Stream {
    file: BufWriter<File>,
    enc: mp3lame_encoder::Encoder,
    buf: Vec<u8>,
}

impl Mp3Stream {
    fn create(path: &Path, rate: u32) -> Result<Self> {
        use mp3lame_encoder::{Bitrate, Builder, Quality};
        let mut b = Builder::new().ok_or_else(|| anyhow!("could not start the MP3 encoder"))?;
        let err = |e: mp3lame_encoder::BuildError| anyhow!("MP3 encoder: {e:?}");
        b.set_num_channels(2).map_err(err)?;
        b.set_sample_rate(rate).map_err(err)?;
        b.set_brate(Bitrate::Kbps320).map_err(err)?;
        b.set_quality(Quality::NearBest).map_err(err)?;
        b.set_to_write_vbr_tag(true).map_err(err)?;
        let enc = b.build().map_err(err)?;
        let file = BufWriter::new(File::create(path).with_context(|| format!("create {}", path.display()))?);
        Ok(Self { file, enc, buf: Vec::new() })
    }

    fn write(&mut self, interleaved: &[f32]) -> Result<()> {
        self.buf.clear();
        // LAME's worst case: 1.25 × samples + 7200 bytes.
        self.buf.reserve(interleaved.len() / 2 * 5 / 4 + 7200);
        self.enc
            .encode_to_vec(mp3lame_encoder::InterleavedPcm(interleaved), &mut self.buf)
            .map_err(|e| anyhow!("MP3 encode: {e:?}"))?;
        self.file.write_all(&self.buf)?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.buf.clear();
        self.buf.reserve(7200);
        self.enc
            .flush_to_vec::<mp3lame_encoder::FlushNoGap>(&mut self.buf)
            .map_err(|e| anyhow!("MP3 flush: {e:?}"))?;
        self.file.write_all(&self.buf)?;
        let mut tag = Vec::with_capacity(self.enc.lame_tag_size());
        let lame_tag = self.enc.lame_tag_encode_to_vec(&mut tag).is_some();
        let mut file = self.file.into_inner().map_err(|e| anyhow!("flush: {e}"))?;
        if lame_tag {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&tag)?;
        }
        file.sync_all().ok();
        Ok(())
    }
}

/// Ogg Opus writer (RFC 7845): OpusHead + OpusTags, 20 ms packets, granule positions that let
/// decoders trim the encoder delay and the final padding exactly.
struct OpusStream {
    w: ogg::writing::PacketWriter<'static, BufWriter<File>>,
    enc: audiopus::coder::Encoder,
    pre_skip: u64,
    pending: Vec<f32>,
    /// Input frames received.
    input: u64,
    /// Frames encoded so far (including the pre-skip offset), i.e. the next granule position.
    encoded: u64,
    held: Option<(Vec<u8>, u64)>,
    out: Vec<u8>,
}

const OPUS_SERIAL: u32 = 0x0d1c_e5ed;
const OPUS_FRAME: usize = 960;

impl OpusStream {
    fn create(path: &Path) -> Result<Self> {
        use audiopus::{coder::Encoder, Application, Bitrate, Channels, SampleRate};
        let mut enc = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio)
            .map_err(|e| anyhow!("Opus encoder: {e}"))?;
        enc.set_bitrate(Bitrate::BitsPerSecond(OPUS_BITRATE)).map_err(|e| anyhow!("Opus bitrate: {e}"))?;
        let pre_skip = enc.lookahead().map_err(|e| anyhow!("Opus lookahead: {e}"))? as u64;
        let file = BufWriter::new(File::create(path).with_context(|| format!("create {}", path.display()))?);
        let mut w = ogg::writing::PacketWriter::new(file);
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(2);
        head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        w.write_packet(head, OPUS_SERIAL, ogg::writing::PacketWriteEndInfo::EndPage, 0)?;
        let vendor = b"DJX";
        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.write_packet(tags, OPUS_SERIAL, ogg::writing::PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self { w, enc, pre_skip, pending: Vec::new(), input: 0, encoded: 0, held: None, out: vec![0u8; 4000] })
    }

    fn encode_frame(&mut self, frame: &[f32]) -> Result<()> {
        let n = self.enc.encode_float(frame, &mut self.out).map_err(|e| anyhow!("Opus encode: {e}"))?;
        self.encoded += OPUS_FRAME as u64;
        // Hold one packet back so the last one can be marked end-of-stream.
        if let Some((pkt, gp)) = self.held.replace((self.out[..n].to_vec(), self.encoded)) {
            self.w.write_packet(pkt, OPUS_SERIAL, ogg::writing::PacketWriteEndInfo::NormalPacket, gp)?;
        }
        Ok(())
    }

    fn write(&mut self, interleaved: &[f32]) -> Result<()> {
        self.input += (interleaved.len() / 2) as u64;
        self.pending.extend_from_slice(interleaved);
        let mut off = 0;
        while self.pending.len() - off >= OPUS_FRAME * 2 {
            let frame: Vec<f32> = self.pending[off..off + OPUS_FRAME * 2].to_vec();
            self.encode_frame(&frame)?;
            off += OPUS_FRAME * 2;
        }
        self.pending.drain(..off);
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        // Pad so the decoder's delay (pre-skip) still yields every input sample.
        let end = self.input + self.pre_skip;
        while self.encoded < end {
            let mut frame = std::mem::take(&mut self.pending);
            frame.resize(OPUS_FRAME * 2, 0.0);
            self.encode_frame(&frame)?;
        }
        if let Some((pkt, _)) = self.held.take() {
            // The final granule position marks where the real audio ends (end trimming).
            self.w.write_packet(pkt, OPUS_SERIAL, ogg::writing::PacketWriteEndInfo::EndStream, end)?;
        }
        let mut file = self.w.into_inner().into_inner().map_err(|e| anyhow!("flush: {e}"))?;
        file.flush()?;
        file.sync_all().ok();
        Ok(())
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
pub fn cue_sheet(plan: &MixPlan, title: &str, performer: &str, audio_file_name: &str, file_type: &str) -> String {
    let mut out = String::new();
    out.push_str("REM GENRE \"DJ Mix\"\n");
    out.push_str(&format!("REM COMMENT \"{}\"\n", cue_text(CREDIT)));
    out.push_str(&format!("PERFORMER \"{}\"\n", cue_text(if performer.trim().is_empty() { "DJX" } else { performer })));
    out.push_str(&format!("TITLE \"{}\"\n", cue_text(title)));
    out.push_str(&format!("FILE \"{}\" {file_type}\n", cue_text(audio_file_name)));
    for (i, (track, start)) in plan.tracks.iter().zip(plan.track_start_times()).enumerate() {
        out.push_str(&format!("  TRACK {:02} AUDIO\n", i + 1));
        out.push_str(&format!("    TITLE \"{}\"\n", cue_text(&track.title)));
        out.push_str(&format!("    PERFORMER \"{}\"\n", cue_text(&track.artist)));
        out.push_str(&format!("    INDEX 01 {}\n", cue_time(start)));
    }
    out
}

/// Run the renderer over the whole plan, handing each chunk of audible output (limiter latency
/// removed) to `each`. `progress` gets 0..1 and cancels the render by returning `false`.
fn render_pass(
    plan: &Arc<MixPlan>,
    rate: u32,
    mut each: impl FnMut(&mut [f32]) -> Result<()>,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<u64> {
    let total = plan.total_duration().max(1e-6);
    let mut renderer = MixRenderer::new(rate, plan.clone(), Cursor { segment: 0, local: 0.0 }, false);
    let mut provider = SyncProvider { plan, rate, cache: HashMap::new(), error: None };
    let mut buf = vec![0f32; renderer.chunk_frames() * 2];
    let mut skip = renderer.limiter_latency() * 2;
    let mut frames: u64 = 0;
    let mut chunks = 0u64;
    loop {
        match renderer.render(&mut provider, &mut buf) {
            RenderOutcome::Rendered => {}
            RenderOutcome::Finished => break,
            RenderOutcome::Buffering => {
                bail!(provider.error.clone().unwrap_or_else(|| "track could not be decoded".into()))
            }
        }
        let from = skip.min(buf.len());
        skip -= from;
        let out = &mut buf[from..];
        frames += (out.len() / 2) as u64;
        each(out)?;
        chunks += 1;
        if chunks.is_multiple_of(64) && !progress((frames as f64 / rate as f64 / total).min(0.999)) {
            bail!("export cancelled");
        }
    }
    let mut tail = renderer.drain_limiter();
    frames += (tail.len() / 2) as u64;
    each(&mut tail)?;
    Ok(frames)
}

fn meter(rate: u32, mode: ebur128::Mode) -> Result<ebur128::EbuR128> {
    ebur128::EbuR128::new(2, rate, mode).map_err(|e| anyhow!("loudness meter: {e:?}"))
}

fn lufs(m: &ebur128::EbuR128) -> Option<f64> {
    m.loudness_global().ok().filter(|v| v.is_finite())
}

/// Gain (dB) that brings a mix measured at `integrated` LUFS with `true_peak_db` dBTP to
/// [`TARGET_LUFS`] without pushing the peak above [`TRUE_PEAK_CEILING_DB`]. Quieter-than-target
/// mixes are only raised as far as their peaks allow; nothing is limited or clipped.
pub fn normalize_gain_db(integrated: Option<f64>, true_peak_db: f64) -> f64 {
    match integrated {
        Some(i) => (TARGET_LUFS - i).min(TRUE_PEAK_CEILING_DB - true_peak_db).clamp(-30.0, 20.0),
        None => 0.0,
    }
}

/// Render `plan` to `out_path`. `progress(fraction)` is called periodically; returning `false`
/// cancels the export (partial files are removed).
pub fn export_mix(
    plan: Arc<MixPlan>,
    out_path: &Path,
    options: ExportOptions,
    tags: &MixTags,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<ExportOutcome> {
    if plan.tracks.is_empty() {
        bail!("playlist is empty");
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let format = options.format;
    let rate = format.sample_rate(options.sample_rate);

    // Pass 1 (normalising only): measure integrated loudness and true peak.
    let mut gain_db = 0.0;
    let mut measured = None;
    if options.normalize {
        let mut m = meter(rate, ebur128::Mode::I | ebur128::Mode::TRUE_PEAK)?;
        render_pass(&plan, rate, |x| m.add_frames_f32(x).map_err(|e| anyhow!("loudness: {e:?}")), |p| progress(0.5 * p))?;
        let peak = (0..2).filter_map(|c| m.true_peak(c).ok()).fold(0.0f64, f64::max);
        let peak_db = if peak > 0.0 { 20.0 * peak.log10() } else { -120.0 };
        measured = lufs(&m);
        gain_db = normalize_gain_db(measured, peak_db);
    }
    let (from, span) = if options.normalize { (0.5, 0.5) } else { (0.0, 1.0) };
    let gain = 10f32.powf(gain_db as f32 / 20.0);

    let mut sink = Sink::create(format, out_path, rate)?;
    let mut m = meter(rate, ebur128::Mode::I)?;
    let result = render_pass(
        &plan,
        rate,
        |x| {
            if gain != 1.0 {
                x.iter_mut().for_each(|v| *v *= gain);
            }
            if !options.normalize {
                m.add_frames_f32(x).map_err(|e| anyhow!("loudness: {e:?}"))?;
            }
            sink.write(x)
        },
        |p| progress(from + span * p),
    );
    let frames = match result {
        Ok(f) => f,
        Err(e) => {
            drop(sink);
            let _ = std::fs::remove_file(out_path);
            return Err(e);
        }
    };
    sink.finish()?;
    write_tags(out_path, tags)?;
    let loudness_lufs = if options.normalize { measured.map(|i| i + gain_db) } else { lufs(&m) };

    let cue_path = out_path.with_extension("cue");
    let file_name = out_path.file_name().and_then(|n| n.to_str()).unwrap_or("mix.wav");
    let title = if tags.title.trim().is_empty() { "DJX Mix" } else { tags.title.trim() };
    std::fs::write(&cue_path, cue_sheet(&plan, title, &tags.artist, file_name, format.cue_file_type()))?;
    progress(1.0);
    Ok(ExportOutcome {
        audio_path: out_path.to_path_buf(),
        cue_path,
        duration_secs: frames as f64 / rate as f64,
        frames,
        sample_rate: rate,
        loudness_lufs,
        gain_db,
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

    fn cover() -> Vec<u8> {
        let mut v = Vec::new();
        image::RgbImage::from_pixel(32, 32, image::Rgb([200, 30, 30]))
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new(&mut v))
            .unwrap();
        v
    }

    fn opts(format: MixFormat, normalize: bool) -> ExportOptions {
        ExportOptions { format, sample_rate: 22_050, normalize }
    }

    fn integrated(path: &Path, rate: u32) -> f64 {
        let d = decode_file(path, rate, Layout::Stereo).unwrap();
        let mut m = meter(rate, ebur128::Mode::I).unwrap();
        m.add_frames_f32(&d.samples).unwrap();
        lufs(&m).unwrap()
    }

    #[test]
    fn exports_every_format_with_tags_and_cue() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(dir.path());
        let expected = plan.total_duration();
        for (format, name, codec) in [
            (MixFormat::Wav24, "mix.wav", "PCM"),
            (MixFormat::Flac24, "mix.flac", "FLAC"),
            (MixFormat::Mp3, "mix.mp3", "MP3"),
            (MixFormat::Opus, "mix.opus", "Opus"),
        ] {
            let out = dir.path().join(name);
            let mut last = 0.0;
            let tags = MixTags {
                title: "Test Mix".into(),
                artist: "DJ Test".into(),
                comment: "Warm-up set".into(),
                year: "2026".into(),
                cover: Some(cover()),
                ..Default::default()
            };
            let res = export_mix(plan.clone(), &out, opts(format, false), &tags, |p| {
                assert!(p >= last);
                last = p;
                true
            })
            .unwrap();
            assert_eq!(res.sample_rate, format.sample_rate(22_050));
            assert!((res.duration_secs - expected).abs() < 0.05, "{name}: {} vs {expected}", res.duration_secs);
            assert_eq!(last, 1.0);
            assert!(res.loudness_lufs.is_some_and(|l| l < -3.0 && l > -40.0), "{name}: {:?}", res.loudness_lufs);
            let decoded = decode_file(&out, res.sample_rate, Layout::Stereo).unwrap();
            // Decoded natively (Symphonia, or libopus for Opus), not via the ffmpeg fallback.
            assert_eq!(decoded.codec, codec, "{name}");
            let secs = decoded.frames() as f64 / res.sample_rate as f64;
            // Lossless formats are sample-exact; MP3/Opus trim their encoder delay and padding.
            let slack = if matches!(format, MixFormat::Wav24 | MixFormat::Flac24) { 1e-9 } else { 0.06 };
            assert!((secs - res.duration_secs).abs() <= slack, "{name}: decoded {secs} vs {}", res.duration_secs);
            let rms = (decoded.samples.iter().map(|v| v * v).sum::<f32>() / decoded.samples.len() as f32).sqrt();
            assert!(rms > 0.05, "{name}: mix is silent");
            let peak = decoded.samples.iter().fold(0f32, |m, v| m.max(v.abs()));
            assert!(peak < 1.0, "{name}: peak {peak}");
            let cue = std::fs::read_to_string(&res.cue_path).unwrap();
            let kind = if format == MixFormat::Mp3 { "MP3" } else { "WAVE" };
            assert!(cue.contains(&format!("FILE \"{name}\" {kind}")), "{cue}");
            assert_eq!(cue.matches("TRACK ").count(), 3);
            assert!(cue.contains("INDEX 01 00:00:00"));
            assert!(cue.contains(CREDIT));
            // Tags: user fields plus the credit line under the comment, and embedded artwork.
            use lofty::prelude::*;
            let tagged = lofty::read_from_path(&out).unwrap();
            let tag = tagged.primary_tag().expect("tag written");
            assert_eq!(tag.title().as_deref(), Some("Test Mix"), "{name}");
            assert_eq!(tag.artist().as_deref(), Some("DJ Test"), "{name}");
            let comment = tag.comment().unwrap().to_string();
            assert!(comment.starts_with("Warm-up set") && comment.ends_with(CREDIT), "{name}: {comment}");
            assert_eq!(tag.pictures().len(), 1, "{name}");
        }
        let reader = hound::WavReader::open(dir.path().join("mix.wav")).unwrap();
        assert_eq!(reader.spec().bits_per_sample, 24);
        // MP3 and Opus are much smaller than the 24-bit WAV.
        let size = |n: &str| std::fs::metadata(dir.path().join(n)).unwrap().len();
        assert!(size("mix.mp3") * 3 < size("mix.wav"));
        assert!(size("mix.opus") * 5 < size("mix.wav"));
    }

    #[test]
    fn normalising_reaches_streaming_loudness() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(dir.path());
        for format in [MixFormat::Flac24, MixFormat::Mp3] {
            let plain = dir.path().join(format!("plain.{}", format.extension()));
            let loud = dir.path().join(format!("norm.{}", format.extension()));
            let a = export_mix(plan.clone(), &plain, opts(format, false), &MixTags::default(), |_| true).unwrap();
            let mut last = 0.0;
            let b = export_mix(plan.clone(), &loud, opts(format, true), &MixTags::default(), |p| {
                assert!(p >= last, "progress runs once across both passes");
                last = p;
                true
            })
            .unwrap();
            assert_eq!(a.gain_db, 0.0);
            assert!(b.gain_db.abs() > 0.5, "the test mix is not already at -14 LUFS: {}", b.gain_db);
            // The tone mix is louder than the target with plenty of peak headroom, so it lands on it.
            assert!(a.loudness_lufs.unwrap() > TARGET_LUFS + 0.5, "{format:?}: {:?}", a.loudness_lufs);
            assert!((b.loudness_lufs.unwrap() - TARGET_LUFS).abs() < 0.3, "{format:?}: {:?}", b.loudness_lufs);
            let measured = integrated(&loud, b.sample_rate);
            assert!((measured - b.loudness_lufs.unwrap()).abs() < 0.3, "{format:?}: file {measured} vs reported {:?}", b.loudness_lufs);
            assert!((b.duration_secs - a.duration_secs).abs() < 1e-9, "same length");
        }
    }

    #[test]
    fn normalising_never_raises_peaks_past_the_ceiling() {
        // Loud mix: turned down to the target.
        assert!((normalize_gain_db(Some(-8.0), -0.3) - -6.0).abs() < 1e-9);
        // Quiet mix with headroom: raised to the target.
        assert!((normalize_gain_db(Some(-20.0), -9.0) - 6.0).abs() < 1e-9);
        // Quiet but peaky: raised only until the true peak reaches -1 dBTP.
        assert!((normalize_gain_db(Some(-20.0), -3.0) - 2.0).abs() < 1e-9);
        // Silence: untouched.
        assert_eq!(normalize_gain_db(None, -120.0), 0.0);
    }

    #[test]
    fn export_can_be_cancelled_and_reports_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let plan = plan_for(dir.path());
        let out = dir.path().join("cancel.wav");
        let err = export_mix(plan.clone(), &out, opts(MixFormat::Wav24, false), &MixTags::default(), |_| false).unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!(!out.exists());

        let mut broken = (*plan).clone();
        broken.tracks[1].path = "/nope/missing.wav".into();
        let err = export_mix(Arc::new(broken), &out, opts(MixFormat::Wav24, false), &MixTags::default(), |_| true).unwrap_err();
        assert!(err.to_string().contains("missing.wav"), "{err}");
    }

    #[test]
    fn cue_time_format() {
        assert_eq!(cue_time(0.0), "00:00:00");
        assert_eq!(cue_time(61.5), "01:01:38");
        assert_eq!(cue_time(3725.0), "62:05:00");
    }
}
