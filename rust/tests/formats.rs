//! End-to-end format coverage: a synthetic drum loop is encoded by the system `ffmpeg` into every
//! supported container/codec, then decoded and analysed by djx_core. Skips (with a note) when
//! ffmpeg or a specific encoder is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

use djx_core::analyzer::{analyze, ANALYSIS_RATE};
use djx_core::decoder::{decode_file, Layout};

const SR: u32 = 44_100;
const BPM: f64 = 126.0;
const SECS: f64 = 24.0;

fn drum_loop() -> Vec<f32> {
    let n = (SECS * SR as f64) as usize;
    let mut x = vec![0f32; n];
    let period = 60.0 / BPM;
    let mut t0 = 0.05;
    let mut beat = 0;
    while t0 < SECS {
        let start = (t0 * SR as f64) as usize;
        let accent = if beat % 4 == 0 { 1.0 } else { 0.6 };
        let mut phase = 0.0f64;
        for i in 0..(0.25 * SR as f64) as usize {
            if start + i >= n {
                break;
            }
            let t = i as f64 / SR as f64;
            phase += 2.0 * std::f64::consts::PI * (50.0 + 100.0 * (-t * 30.0).exp()) / SR as f64;
            x[start + i] += (accent * 0.7 * (-t * 12.0).exp() * phase.sin()) as f32;
        }
        // A sustained A-minor pad so key detection has material.
        beat += 1;
        t0 += period;
    }
    for (i, s) in x.iter_mut().enumerate() {
        let t = i as f64 / SR as f64;
        let pad: f64 = [220.0, 261.63, 329.63].iter().map(|f| (2.0 * std::f64::consts::PI * f * t).sin()).sum();
        *s += (0.05 * pad) as f32;
    }
    x
}

fn write_wav(path: &Path, x: &[f32]) {
    let spec = hound::WavSpec { channels: 2, sample_rate: SR, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for &s in x {
        let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        w.write_sample(v).unwrap();
        w.write_sample(v).unwrap();
    }
    w.finalize().unwrap();
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg").arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn encode(src: &Path, dst: &Path, args: &[&str]) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(src)
        .args(args)
        .arg(dst)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn every_supported_format_decodes_and_analyses() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not installed: skipping multi-format encode test");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("loop.wav");
    write_wav(&wav, &drum_loop());

    let cases: Vec<(&str, Vec<&str>, &str)> = vec![
        ("loop.mp3", vec!["-c:a", "libmp3lame", "-b:a", "192k"], "MP3"),
        ("loop.flac", vec!["-c:a", "flac"], "FLAC"),
        ("loop.aac", vec!["-c:a", "aac", "-b:a", "192k", "-f", "adts"], "AAC"),
        ("loop.m4a", vec!["-c:a", "aac", "-b:a", "192k"], "AAC"),
        ("loop-alac.m4a", vec!["-c:a", "alac"], "ALAC"),
        ("loop.ogg", vec!["-c:a", "libvorbis", "-q:a", "5"], "Vorbis"),
        ("loop.opus", vec!["-c:a", "libopus", "-b:a", "128k"], "Opus"),
        ("loop.aiff", vec!["-c:a", "pcm_s16be"], "PCM"),
        ("loop.wma", vec!["-c:a", "wmav2", "-b:a", "192k"], "WMA"),
        ("loop.wav", vec![], "PCM"),
    ];
    let mut checked = Vec::new();
    for (name, args, codec) in cases {
        let path: PathBuf = dir.path().join(name);
        if name != "loop.wav" && !encode(&wav, &path, &args) {
            eprintln!("encoder for {name} unavailable: skipped");
            continue;
        }
        let audio = decode_file(&path, ANALYSIS_RATE, Layout::Mono).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(audio.codec, codec, "{name}");
        assert!((audio.duration_secs() - SECS).abs() < 0.15, "{name}: duration {}", audio.duration_secs());
        let r = analyze(&audio.samples, audio.sample_rate);
        assert!((r.grid.bpm - BPM).abs() < 0.3, "{name}: bpm {}", r.grid.bpm);
        assert_eq!(r.key.camelot, "8A", "{name}: key {}", r.key.name);
        assert!(r.peaks.low.iter().any(|&v| v > 100), "{name}: low band empty");
        checked.push(name);
    }
    eprintln!("verified formats: {checked:?}");
    assert!(checked.len() >= 8, "too few formats verified: {checked:?}");
}
