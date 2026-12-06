//! Universal audio decoder.
//!
//! * Symphonia: MP3, FLAC, AAC (ADTS), M4A/MP4 (AAC + ALAC), WAV, AIFF, Ogg Vorbis, CAF, MKV/WebM.
//! * libopus (via `audiopus`) + the `ogg` demuxer: `.opus` / Ogg-Opus, with exact pre-skip and
//!   end trimming from granule positions. Opus inside MKV/WebM/MP4 is decoded from Symphonia packets.
//! * WMA/ASF: no Rust decoder exists, so a locally installed `ffmpeg` binary is used when present
//!   (fully offline). Without it a clear error is returned.
//!
//! Every path ends in normalised interleaved `f32` PCM (mono or stereo) at the requested rate.

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;

use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;

/// File extensions DJX imports.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "mp3", "opus", "flac", "aac", "m4a", "mp4", "wav", "wave", "ogg", "oga", "alac", "aiff", "aif",
    "aifc", "wma", "caf", "mka", "webm",
];

pub fn is_supported_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| SUPPORTED_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Output channel layout of a decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Mono,
    Stereo,
}

impl Layout {
    pub fn channels(self) -> usize {
        match self {
            Layout::Mono => 1,
            Layout::Stereo => 2,
        }
    }
}

/// Decoded PCM.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub channels: usize,
    /// Interleaved samples in `[-1, 1]`.
    pub samples: Vec<f32>,
    /// Human readable codec name (e.g. "MP3", "FLAC", "Opus").
    pub codec: String,
    /// Sample rate of the source before resampling.
    pub source_rate: u32,
}

impl DecodedAudio {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Stereo frame at `index`, zero outside the buffer.
    #[inline]
    pub fn frame(&self, index: i64) -> (f32, f32) {
        if index < 0 {
            return (0.0, 0.0);
        }
        let i = index as usize;
        if self.channels == 2 {
            match self.samples.get(2 * i..2 * i + 2) {
                Some(s) => (s[0], s[1]),
                None => (0.0, 0.0),
            }
        } else {
            match self.samples.get(i) {
                Some(&s) => (s, s),
                None => (0.0, 0.0),
            }
        }
    }
}

/// Decode a file to the requested sample rate and layout.
pub fn decode_file(path: &Path, target_rate: u32, layout: Layout) -> Result<DecodedAudio> {
    if !path.is_file() {
        bail!("file not found: {}", path.display());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let raw = if ext == "opus" || ((ext == "ogg" || ext == "oga") && is_ogg_opus(path)) {
        decode_ogg_opus(path)?
    } else {
        match decode_with_symphonia(path, &ext, layout) {
            Ok(raw) => raw,
            Err(sym_err) => match decode_with_ffmpeg(path) {
                Ok(raw) => raw,
                Err(ff_err) => {
                    if ext == "wma" {
                        bail!(
                            "WMA decoding needs a local ffmpeg installation ({ff_err}); symphonia: {sym_err}"
                        );
                    }
                    return Err(sym_err);
                }
            },
        }
    };

    if raw.frames() == 0 {
        bail!("no audio frames decoded from {}", path.display());
    }
    Ok(finish(raw, target_rate, layout))
}

/// Raw decoder output before channel mapping and resampling.
struct RawPcm {
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
    codec: String,
}

impl RawPcm {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
}

fn finish(raw: RawPcm, target_rate: u32, layout: Layout) -> DecodedAudio {
    let out_ch = layout.channels();
    let mapped = if raw.channels == out_ch { raw.samples } else { map_channels(&raw.samples, raw.channels, layout) };
    let samples = if raw.rate == target_rate {
        mapped
    } else {
        resample_interleaved(&mapped, out_ch, raw.rate, target_rate)
    };
    DecodedAudio {
        sample_rate: target_rate,
        channels: out_ch,
        samples,
        codec: raw.codec,
        source_rate: raw.rate,
    }
}

/// Map any channel count to mono or stereo. Multichannel sources use the front pair (plus centre
/// at -3 dB when a third channel exists, which is the common L/R/C ordering).
pub fn map_channels(input: &[f32], channels: usize, layout: Layout) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = input.len() / channels;
    match layout {
        Layout::Mono => {
            let mut out = Vec::with_capacity(frames);
            for f in 0..frames {
                let s = &input[f * channels..(f + 1) * channels];
                let v = if channels == 1 { s[0] } else { 0.5 * (s[0] + s[1]) };
                out.push(v);
            }
            out
        }
        Layout::Stereo => {
            if channels == 2 {
                return input[..frames * 2].to_vec();
            }
            let mut out = Vec::with_capacity(frames * 2);
            for f in 0..frames {
                let s = &input[f * channels..(f + 1) * channels];
                match channels {
                    1 => {
                        out.push(s[0]);
                        out.push(s[0]);
                    }
                    _ => {
                        let c = if channels >= 3 { s[2] * std::f32::consts::FRAC_1_SQRT_2 } else { 0.0 };
                        out.push((s[0] + c).clamp(-1.0, 1.0));
                        out.push((s[1] + c).clamp(-1.0, 1.0));
                    }
                }
            }
            out
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Symphonia path
// ------------------------------------------------------------------------------------------------

/// Decode via Symphonia, mapping channels per packet so mono analysis decodes stay small.
fn decode_with_symphonia(path: &Path, ext: &str, layout: Layout) -> Result<RawPcm> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| anyhow!("unsupported or corrupt container: {e}"))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("no audio track"))?
        .clone();
    let params: AudioCodecParameters = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => bail!("audio track has no codec parameters"),
    };
    let track_id = track.id;

    if params.codec == CODEC_ID_OPUS {
        return decode_symphonia_opus(format.as_mut(), track_id, &params, track.delay);
    }

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| anyhow!("unsupported codec: {e}"))?;
    let codec_name = pretty_codec_name(decoder.codec_info().short_name);

    let mut rate = params.sample_rate.unwrap_or(0);
    let mut channels = params.channels.as_ref().map(|c| c.count()).unwrap_or(0);
    let mut samples: Vec<f32> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut decode_errors = 0usize;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => {
                if samples.is_empty() {
                    bail!("demux error: {e}");
                }
                break;
            }
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                let spec = buf.spec();
                if rate == 0 {
                    rate = spec.rate();
                }
                let ch = spec.channels().count();
                if channels == 0 {
                    channels = ch;
                }
                if ch != channels || buf.frames() == 0 {
                    continue;
                }
                buf.copy_to_vec_interleaved(&mut scratch);
                if channels == layout.channels() {
                    samples.extend_from_slice(&scratch);
                } else {
                    samples.extend(map_channels(&scratch, channels, layout));
                }
            }
            Err(SymError::DecodeError(_)) => {
                decode_errors += 1;
                if decode_errors > 1000 {
                    bail!("too many decode errors");
                }
            }
            Err(SymError::IoError(_)) => break,
            Err(e) => {
                if samples.is_empty() {
                    bail!("decode error: {e}");
                }
                break;
            }
        }
    }
    if rate == 0 || channels == 0 {
        bail!("could not determine sample rate / channel count");
    }
    Ok(RawPcm { rate, channels: layout.channels(), samples, codec: codec_name })
}

fn pretty_codec_name(short: &str) -> String {
    match short.to_ascii_lowercase().as_str() {
        "mp3" | "mpa" => "MP3".into(),
        "mp2" => "MP2".into(),
        "mp1" => "MP1".into(),
        "flac" => "FLAC".into(),
        "aac" => "AAC".into(),
        "alac" => "ALAC".into(),
        "vorbis" => "Vorbis".into(),
        "opus" => "Opus".into(),
        s if s.starts_with("pcm") => "PCM".into(),
        s if s.starts_with("adpcm") => "ADPCM".into(),
        other => other.to_ascii_uppercase(),
    }
}

// ------------------------------------------------------------------------------------------------
// Opus
// ------------------------------------------------------------------------------------------------

/// Parsed `OpusHead` identification header (RFC 7845 §5.1).
#[derive(Debug, Clone, Copy)]
struct OpusHead {
    channels: u8,
    pre_skip: u16,
    output_gain_q8: i16,
    mapping_family: u8,
}

fn parse_opus_head(data: &[u8]) -> Option<OpusHead> {
    if data.len() < 19 || &data[0..8] != b"OpusHead" {
        return None;
    }
    Some(OpusHead {
        channels: data[9],
        pre_skip: u16::from_le_bytes([data[10], data[11]]),
        output_gain_q8: i16::from_le_bytes([data[16], data[17]]),
        mapping_family: data[18],
    })
}

fn is_ogg_opus(path: &Path) -> bool {
    let mut head = [0u8; 64];
    let Ok(mut f) = File::open(path) else { return false };
    let n = f.read(&mut head).unwrap_or(0);
    head[..n].windows(8).any(|w| w == b"OpusHead")
}

/// Stateful libopus decoder that always produces stereo at 48 kHz.
struct OpusStream {
    decoder: audiopus::coder::Decoder,
    buf: Vec<f32>,
}

impl OpusStream {
    fn new(head: &OpusHead) -> Result<Self> {
        if head.channels == 0 || head.channels > 2 || head.mapping_family > 1 {
            bail!(
                "multichannel Opus (mapping family {}, {} channels) is not supported",
                head.mapping_family,
                head.channels
            );
        }
        let decoder = audiopus::coder::Decoder::new(audiopus::SampleRate::Hz48000, audiopus::Channels::Stereo)
            .map_err(|e| anyhow!("opus decoder init: {e}"))?;
        // 120 ms is the largest Opus frame.
        Ok(Self { decoder, buf: vec![0.0; 5760 * 2] })
    }

    fn decode_into(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<()> {
        if packet.is_empty() {
            return Ok(());
        }
        let pkt = audiopus::packet::Packet::try_from(packet).map_err(|e| anyhow!("opus packet: {e}"))?;
        let signals = audiopus::MutSignals::try_from(&mut self.buf[..]).map_err(|e| anyhow!("opus buffer: {e}"))?;
        let frames = self
            .decoder
            .decode_float(Some(pkt), signals, false)
            .map_err(|e| anyhow!("opus decode: {e}"))?;
        out.extend_from_slice(&self.buf[..frames * 2]);
        Ok(())
    }
}

fn apply_opus_gain(samples: &mut [f32], gain_q8: i16) {
    if gain_q8 == 0 {
        return;
    }
    let gain = 10f32.powf(gain_q8 as f32 / 256.0 / 20.0);
    for s in samples.iter_mut() {
        *s = (*s * gain).clamp(-1.0, 1.0);
    }
}

/// Ogg-Opus via the `ogg` crate packet reader and libopus.
fn decode_ogg_opus(path: &Path) -> Result<RawPcm> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut reader = ogg::reading::PacketReader::new(BufReader::new(file));

    let mut head: Option<OpusHead> = None;
    let mut serial = 0u32;
    // Identification header.
    while head.is_none() {
        let pkt = reader
            .read_packet()
            .map_err(|e| anyhow!("ogg read: {e}"))?
            .ok_or_else(|| anyhow!("no OpusHead packet"))?;
        if let Some(h) = parse_opus_head(&pkt.data) {
            head = Some(h);
            serial = pkt.stream_serial();
        }
    }
    let head = head.expect("checked above");
    let mut stream = OpusStream::new(&head)?;

    let mut samples: Vec<f32> = Vec::new();
    let mut seen_tags = false;
    let mut last_granule: Option<u64> = None;
    while let Some(pkt) = reader.read_packet().map_err(|e| anyhow!("ogg read: {e}"))? {
        if pkt.stream_serial() != serial {
            continue;
        }
        if !seen_tags {
            seen_tags = true;
            if pkt.data.starts_with(b"OpusTags") {
                continue;
            }
        }
        stream.decode_into(&pkt.data, &mut samples)?;
        if pkt.last_in_page() {
            last_granule = Some(pkt.absgp_page());
        }
    }

    let pre_skip = head.pre_skip as usize;
    let total_frames = samples.len() / 2;
    let mut end = total_frames;
    if let Some(g) = last_granule {
        // Granule positions count 48 kHz samples including the pre-skip.
        let valid = (g as usize).saturating_sub(pre_skip);
        end = end.min(pre_skip + valid);
    }
    let start = pre_skip.min(end);
    let mut pcm = samples[start * 2..end * 2].to_vec();
    apply_opus_gain(&mut pcm, head.output_gain_q8);
    Ok(RawPcm { rate: 48_000, channels: 2, samples: pcm, codec: "Opus".into() })
}

/// Opus inside a Symphonia-demuxed container (MKV/WebM/MP4).
fn decode_symphonia_opus(
    format: &mut dyn symphonia::core::formats::FormatReader,
    track_id: u32,
    params: &AudioCodecParameters,
    delay: Option<u32>,
) -> Result<RawPcm> {
    let head = params
        .extra_data
        .as_deref()
        .and_then(parse_opus_head)
        .unwrap_or(OpusHead {
            channels: params.channels.as_ref().map(|c| c.count() as u8).unwrap_or(2),
            pre_skip: delay.unwrap_or(312).min(u16::MAX as u32) as u16,
            output_gain_q8: 0,
            mapping_family: 0,
        });
    let mut stream = OpusStream::new(&head)?;
    let mut samples = Vec::new();
    loop {
        match format.next_packet() {
            Ok(Some(p)) => {
                if p.track_id == track_id {
                    stream.decode_into(&p.data, &mut samples)?;
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    let skip = (head.pre_skip as usize).min(samples.len() / 2);
    let mut pcm = samples[skip * 2..].to_vec();
    apply_opus_gain(&mut pcm, head.output_gain_q8);
    Ok(RawPcm { rate: 48_000, channels: 2, samples: pcm, codec: "Opus".into() })
}

// ------------------------------------------------------------------------------------------------
// ffmpeg bridge (WMA and anything Symphonia cannot open)
// ------------------------------------------------------------------------------------------------

fn find_ffmpeg() -> Option<std::path::PathBuf> {
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(exe))
        .find(|candidate| candidate.is_file())
}

fn decode_with_ffmpeg(path: &Path) -> Result<RawPcm> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| anyhow!("ffmpeg not found on PATH"))?;
    let (rate, native_channels) = probe_stream_ffmpeg(path).ok_or_else(|| anyhow!("ffmpeg found no audio stream"))?;
    // Mono stays mono (ffmpeg's mono->stereo upmix would attenuate by 3 dB); >2 channels use
    // ffmpeg's standard downmix.
    let channels = if native_channels == 1 { 1 } else { 2 };
    let output = Command::new(ffmpeg)
        .arg("-nostdin")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-f", "f32le", "-acodec", "pcm_f32le", "-ac", if channels == 1 { "1" } else { "2" }, "-"])
        .output()
        .context("spawn ffmpeg")?;
    if !output.status.success() {
        bail!("ffmpeg failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let samples: Vec<f32> = output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let codec = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_uppercase())
        .unwrap_or_else(|| "FFMPEG".into());
    Ok(RawPcm { rate, channels, samples, codec })
}

/// ffmpeg prints the stream description on stderr with `-i` alone, e.g.
/// `Stream #0:0: Audio: wmav2, 44100 Hz, stereo, fltp, 128 kb/s`. Returns (rate, channels).
fn probe_stream_ffmpeg(path: &Path) -> Option<(u32, usize)> {
    let ffmpeg = find_ffmpeg()?;
    let out = Command::new(ffmpeg).arg("-nostdin").arg("-hide_banner").arg("-i").arg(path).output().ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().find(|l| l.contains("Audio:"))?;
    let idx = line.find(" Hz")?;
    let head = &line[..idx];
    let start = head.rfind(|c: char| !c.is_ascii_digit())? + 1;
    let rate: u32 = head[start..].parse().ok()?;
    let rest = line[idx + 3..].trim_start_matches(',').trim_start();
    let layout = rest.split(',').next().unwrap_or("").trim();
    let channels = match layout {
        "mono" => 1,
        "stereo" | "" => 2,
        other => other.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(6),
    };
    Some((rate, channels))
}

/// Peek a file's duration cheaply from container headers (used before full analysis).
pub fn probe_duration(path: &Path) -> Option<f64> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let rate = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.sample_rate?,
        _ => return None,
    };
    track.num_frames.map(|n| n as f64 / rate as f64)
}

// ------------------------------------------------------------------------------------------------
// Resampling: Kaiser-windowed sinc, polyphase.
// ------------------------------------------------------------------------------------------------

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Zeroth-order modified Bessel function of the first kind.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < 1e-12 * sum {
            break;
        }
    }
    sum
}

/// High quality sample-rate conversion of interleaved audio.
///
/// Rates are reduced to `up/down`; when `up <= 4096` every output sample uses an exact polyphase
/// kernel, otherwise 4096 phases are linearly interpolated.
pub fn resample_interleaved(input: &[f32], channels: usize, from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let channels = channels.max(1);
    let in_frames = input.len() / channels;
    let g = gcd(from as u64, to as u64);
    let up = to as u64 / g;
    let down = from as u64 / g;

    // Cut-off relative to the input rate (cycles/sample), slightly below the lower Nyquist.
    let ratio = to as f64 / from as f64;
    let fc = 0.5 * ratio.min(1.0) * 0.93;
    // Kernel half-width in input samples: 32 zero crossings of the cut-off sinc per side
    // (~2 kHz transition band at 48 kHz, >90 dB stop-band with the Kaiser window below).
    let half = ((16.0 / fc).ceil() as i64).max(16);
    let taps = (2 * half) as usize;
    let beta = 9.0;
    let i0_beta = bessel_i0(beta);

    let exact = up <= 4096;
    let phases = if exact { up as usize } else { 4096usize };
    // table[p][k] for offset frac = p/phases; tap k covers input index (base - half + 1 + k).
    let mut table = vec![0f32; (phases + 1) * taps];
    for p in 0..=phases {
        let frac = p as f64 / phases as f64;
        let mut sum = 0.0;
        let row = &mut table[p * taps..(p + 1) * taps];
        for (k, slot) in row.iter_mut().enumerate() {
            let offset = (k as i64 - half + 1) as f64 - frac;
            let x = 2.0 * fc * offset;
            let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
            let t = offset / half as f64;
            let w = if t.abs() >= 1.0 { 0.0 } else { bessel_i0(beta * (1.0 - t * t).sqrt()) / i0_beta };
            let v = 2.0 * fc * sinc * w;
            *slot = v as f32;
            sum += v;
        }
        // Normalise DC gain per phase.
        if sum.abs() > 1e-9 {
            for slot in row.iter_mut() {
                *slot = (*slot as f64 / sum) as f32;
            }
        }
    }

    let out_frames = ((in_frames as u128 * up as u128).div_ceil(down as u128)) as usize;
    let mut out = vec![0f32; out_frames * channels];
    let mut kernel = vec![0f32; taps];
    let mut acc = vec![0f32; channels];

    for n in 0..out_frames {
        let (base, frac_num) = {
            let pos = n as u128 * down as u128;
            ((pos / up as u128) as i64, (pos % up as u128) as u64)
        };
        let row: &[f32] = if exact {
            let p = frac_num as usize;
            &table[p * taps..(p + 1) * taps]
        } else {
            let f = frac_num as f64 / up as f64 * phases as f64;
            let p0 = (f.floor() as usize).min(phases - 1);
            let t = (f - p0 as f64) as f32;
            let r0 = &table[p0 * taps..(p0 + 1) * taps];
            let r1 = &table[(p0 + 1) * taps..(p0 + 2) * taps];
            for k in 0..taps {
                kernel[k] = r0[k] + (r1[k] - r0[k]) * t;
            }
            &kernel
        };
        acc.iter_mut().for_each(|a| *a = 0.0);
        let first = base - half + 1;
        if first >= 0 && (first as usize + taps) <= in_frames {
            let start = first as usize;
            for (k, &w) in row.iter().enumerate() {
                let idx = (start + k) * channels;
                for c in 0..channels {
                    acc[c] += input[idx + c] * w;
                }
            }
        } else {
            for (k, &w) in row.iter().enumerate() {
                let i = first + k as i64;
                if i < 0 || i as usize >= in_frames {
                    continue;
                }
                let idx = i as usize * channels;
                for c in 0..channels {
                    acc[c] += input[idx + c] * w;
                }
            }
        }
        out[n * channels..(n + 1) * channels].copy_from_slice(&acc);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    pub fn sine(freq: f64, rate: u32, secs: f64, amp: f32) -> Vec<f32> {
        let n = (rate as f64 * secs) as usize;
        (0..n).map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32).collect()
    }

    pub fn write_wav(path: &Path, mono: &[f32], rate: u32, bits: u16, channels: u16) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        let scale = ((1i64 << (bits - 1)) - 1) as f32;
        for &s in mono {
            for _ in 0..channels {
                w.write_sample((s * scale).round() as i32).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    fn write_aiff(path: &Path, mono: &[f32], rate: u32) {
        // Minimal 16-bit mono AIFF writer (COMM + SSND).
        fn ext80(rate: f64) -> [u8; 10] {
            let mut out = [0u8; 10];
            let exp = rate.log2().floor() as i32;
            let mant = (rate / 2f64.powi(exp) * (1u64 << 63) as f64) as u64;
            let e = (exp + 16383) as u16;
            out[0..2].copy_from_slice(&e.to_be_bytes());
            out[2..10].copy_from_slice(&mant.to_be_bytes());
            out
        }
        let n = mono.len() as u32;
        let ssnd_len = 8 + n * 2;
        let form_len = 4 + (8 + 18) + (8 + ssnd_len);
        let mut f = File::create(path).unwrap();
        f.write_all(b"FORM").unwrap();
        f.write_all(&form_len.to_be_bytes()).unwrap();
        f.write_all(b"AIFF").unwrap();
        f.write_all(b"COMM").unwrap();
        f.write_all(&18u32.to_be_bytes()).unwrap();
        f.write_all(&1u16.to_be_bytes()).unwrap();
        f.write_all(&n.to_be_bytes()).unwrap();
        f.write_all(&16u16.to_be_bytes()).unwrap();
        f.write_all(&ext80(rate as f64)).unwrap();
        f.write_all(b"SSND").unwrap();
        f.write_all(&ssnd_len.to_be_bytes()).unwrap();
        f.write_all(&0u32.to_be_bytes()).unwrap();
        f.write_all(&0u32.to_be_bytes()).unwrap();
        for &s in mono {
            f.write_all(&((s * 32767.0).round() as i16).to_be_bytes()).unwrap();
        }
    }

    fn write_flac(path: &Path, mono: &[f32], rate: u32) {
        use flacenc::component::BitRepr;
        use flacenc::error::Verify;
        let ints: Vec<i32> = mono.iter().map(|&s| (s * 32767.0).round() as i32).collect();
        let config = flacenc::config::Encoder::default().into_verified().unwrap();
        let source = flacenc::source::MemSource::from_samples(&ints, 1, 16, rate as usize);
        let mut stream = flacenc::encode_with_fixed_block_size(&config, source, 4096).unwrap();
        // flacenc counts the short final block in min_block_size, which the spec excludes.
        stream.stream_info_mut().set_block_sizes(4096, 4096).unwrap();
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).unwrap();
        std::fs::write(path, sink.as_slice()).unwrap();
    }

    fn write_ogg_opus(path: &Path, stereo: &[f32]) {
        let enc = audiopus::coder::Encoder::new(
            audiopus::SampleRate::Hz48000,
            audiopus::Channels::Stereo,
            audiopus::Application::Audio,
        )
        .unwrap();
        let file = File::create(path).unwrap();
        let mut w = ogg::writing::PacketWriter::new(file);
        let serial = 0x0d1c_e5ed;
        let pre_skip: u16 = 312;
        let mut head = Vec::new();
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(2);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        w.write_packet(head, serial, ogg::writing::PacketWriteEndInfo::EndPage, 0).unwrap();
        let mut tags = Vec::new();
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&3u32.to_le_bytes());
        tags.extend_from_slice(b"djx");
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.write_packet(tags, serial, ogg::writing::PacketWriteEndInfo::EndPage, 0).unwrap();
        let frame = 960; // 20 ms
        let total = stereo.len() / 2;
        // The encoder delay (pre-skip) shifts everything; pad the tail so the whole input decodes.
        let padded = total + pre_skip as usize;
        let chunks = padded.div_ceil(frame);
        let mut out = vec![0u8; 4000];
        for c in 0..chunks {
            let mut pcm = vec![0f32; frame * 2];
            let start = (c * frame * 2).min(stereo.len());
            let end = ((c + 1) * frame * 2).min(stereo.len());
            pcm[..end - start].copy_from_slice(&stereo[start..end]);
            let n = enc.encode_float(&pcm, &mut out).unwrap();
            let gp = ((c + 1) * frame).min(padded) as u64;
            let info = if c + 1 == chunks {
                ogg::writing::PacketWriteEndInfo::EndStream
            } else {
                ogg::writing::PacketWriteEndInfo::NormalPacket
            };
            w.write_packet(out[..n].to_vec(), serial, info, gp).unwrap();
        }
    }

    fn dominant_freq(samples: &[f32], rate: u32) -> f64 {
        // Count zero crossings over the steady-state middle section.
        let a = samples.len() / 4;
        let b = 3 * samples.len() / 4;
        let mut crossings = 0;
        for i in a + 1..b {
            if (samples[i - 1] <= 0.0) != (samples[i] <= 0.0) {
                crossings += 1;
            }
        }
        crossings as f64 / 2.0 / ((b - a) as f64 / rate as f64)
    }

    #[test]
    fn decodes_wav_16_and_24_bit_with_resampling() {
        let dir = tempfile::tempdir().unwrap();
        let tone = sine(440.0, 44_100, 2.0, 0.5);
        for bits in [16u16, 24] {
            let p = dir.path().join(format!("t{bits}.wav"));
            write_wav(&p, &tone, 44_100, bits, 2);
            let d = decode_file(&p, 48_000, Layout::Stereo).unwrap();
            assert_eq!(d.sample_rate, 48_000);
            assert_eq!(d.channels, 2);
            assert!((d.duration_secs() - 2.0).abs() < 0.01, "duration {}", d.duration_secs());
            let left: Vec<f32> = d.samples.chunks(2).map(|c| c[0]).collect();
            let f = dominant_freq(&left, 48_000);
            assert!((f - 440.0).abs() < 2.0, "freq {f}");
            let peak = left.iter().fold(0f32, |m, &s| m.max(s.abs()));
            assert!((peak - 0.5).abs() < 0.02, "peak {peak}");
            assert_eq!(d.codec, "PCM");
        }
    }

    #[test]
    fn decodes_flac_and_aiff() {
        let dir = tempfile::tempdir().unwrap();
        let tone = sine(1000.0, 48_000, 1.5, 0.4);
        let flac = dir.path().join("t.flac");
        write_flac(&flac, &tone, 48_000);
        let d = decode_file(&flac, 48_000, Layout::Mono).unwrap();
        assert_eq!(d.codec, "FLAC");
        assert_eq!(d.frames(), tone.len());
        let worst = d.samples.iter().zip(&tone).enumerate().max_by(|x, y| (x.1 .0 - x.1 .1).abs().partial_cmp(&(y.1 .0 - y.1 .1).abs()).unwrap()).unwrap();
        eprintln!("DEBUG worst idx {} dec {} src {} first {:?} vs {:?}", worst.0, worst.1 .0, worst.1 .1, &d.samples[..4], &tone[..4]);
        let max_err = d.samples.iter().zip(&tone).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(max_err < 1e-3, "flac error {max_err}");

        let aiff = dir.path().join("t.aiff");
        write_aiff(&aiff, &tone, 48_000);
        let d = decode_file(&aiff, 48_000, Layout::Stereo).unwrap();
        assert_eq!(d.frames(), tone.len());
        let f = dominant_freq(&d.samples.chunks(2).map(|c| c[1]).collect::<Vec<_>>(), 48_000);
        assert!((f - 1000.0).abs() < 3.0, "aiff freq {f}");
    }

    #[test]
    fn decodes_ogg_opus_with_preskip_trim() {
        let dir = tempfile::tempdir().unwrap();
        let mono = sine(330.0, 48_000, 1.0, 0.5);
        let stereo: Vec<f32> = mono.iter().flat_map(|&s| [s, s]).collect();
        let p = dir.path().join("t.opus");
        write_ogg_opus(&p, &stereo);
        let d = decode_file(&p, 44_100, Layout::Stereo).unwrap();
        assert_eq!(d.codec, "Opus");
        assert!((d.duration_secs() - 1.0).abs() < 0.005, "duration {}", d.duration_secs());
        let left: Vec<f32> = d.samples.chunks(2).map(|c| c[0]).collect();
        let f = dominant_freq(&left, 44_100);
        assert!((f - 330.0).abs() < 3.0, "opus freq {f}");
    }

    #[test]
    fn resampler_preserves_tone_and_rejects_aliases() {
        let tone = sine(1000.0, 48_000, 1.0, 0.5);
        let down = resample_interleaved(&tone, 1, 48_000, 44_100);
        assert_eq!(down.len(), 44_100);
        assert!((dominant_freq(&down, 44_100) - 1000.0).abs() < 2.0);
        // 23 kHz is above the 22.05 kHz Nyquist of the target and must be filtered out.
        let alias = sine(23_000.0, 48_000, 0.5, 0.5);
        let out = resample_interleaved(&alias, 1, 48_000, 44_100);
        let rms = (out[2000..out.len() - 2000].iter().map(|s| s * s).sum::<f32>() / (out.len() - 4000) as f32).sqrt();
        assert!(rms < 0.01, "alias rms {rms}");
    }

    #[test]
    fn rejects_missing_and_unsupported_files() {
        assert!(decode_file(Path::new("/definitely/not/here.mp3"), 44_100, Layout::Mono).is_err());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("junk.mp3");
        std::fs::write(&p, b"this is not audio").unwrap();
        assert!(decode_file(&p, 44_100, Layout::Mono).is_err());
        assert!(is_supported_path(Path::new("a/b/Song.FLAC")));
        assert!(!is_supported_path(Path::new("cover.jpg")));
    }
}
