//! flutter_rust_bridge v2 public API. Everything the Flutter UI does goes through here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use flutter_rust_bridge::frb;
use serde::{Deserialize, Serialize};

use crate::analyzer::{self, VocalEnvelope, ANALYSIS_RATE};
use crate::audio_engine::{AudioEngine, EngineMode};
use crate::db::{Db, PlaylistRow, TrackRow};
use crate::decoder::{self, Layout};
use crate::exporter::{self, MixFormat};
use crate::frb_generated::StreamSink;
use crate::metadata;
use crate::mix::{self, Cursor, EnergyProfile, MixPlan, PlanTrack, TrackTiming, TransitionGeometry};
use crate::smart_reorder::{self, ReorderTrack};

// =================================================================================================
// Types shared with Dart
// =================================================================================================

/// One automation breakpoint. `x` is the position across the overlap (0..1), `y` the value
/// (0..1). `step = true` holds `y` until the next node, then jumps (90-degree step).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurveNode {
    pub x: f64,
    pub y: f64,
    pub step: bool,
}

/// The three automation lanes of one deck: Cyan volume, Yellow EQ (bass), Pink FX (filter).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DeckCurves {
    pub volume: Vec<CurveNode>,
    pub eq: Vec<CurveNode>,
    pub fx: Vec<CurveNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionPreset {
    Auto,
    Fade,
    Rise,
    Custom,
}

/// A user-editable transition between two consecutive tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionSpec {
    /// 2, 4, 8 or 16.
    pub bars: u32,
    pub preset: TransitionPreset,
    /// Slip of the incoming track in master beats (positive = incoming material enters earlier).
    pub incoming_offset_beats: i32,
    pub outgoing: DeckCurves,
    pub incoming: DeckCurves,
    /// Outgoing cue (beat index in the outgoing track) chosen by hand; `None` lets Auto place it.
    #[serde(default)]
    pub out_cue_beat: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisState {
    Pending,
    Ready,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TrackInfo {
    pub id: i64,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub cover_path: Option<String>,
    pub bpm: f64,
    pub camelot: String,
    pub key_name: String,
    pub analysis: AnalysisState,
    pub analysis_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WaveformData {
    pub track_id: i64,
    pub peaks_per_second: f64,
    pub low: Vec<u8>,
    pub mid: Vec<u8>,
    pub high: Vec<u8>,
    pub beats: Vec<f64>,
    pub downbeats: Vec<f64>,
    pub duration_secs: f64,
    pub bpm: f64,
    pub beat_period: f64,
    pub first_beat: f64,
    /// Vocal / lead presence 0..255 at `vocal_rate` values per second (empty until known).
    pub vocal: Vec<u8>,
    pub vocal_rate: f64,
}

#[derive(Debug, Clone)]
pub struct PlaylistInfo {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub track_count: u32,
    pub mix_enabled: bool,
    pub can_undo_reorder: bool,
    /// Custom artwork chosen by the user; `None` shows the mosaic.
    pub cover_path: Option<String>,
    /// Covers of the first (up to) four songs, in order; `None` where a song has no art.
    pub mosaic: Vec<Option<String>>,
}

/// Trim of one playlist entry (`trimmed == false` means the whole song plays).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimRange {
    pub trimmed: bool,
    pub start_secs: f64,
    pub end_secs: f64,
}

/// Optional tags for an exported mix. The DJX credit line is always added under the comment.
#[derive(Debug, Clone)]
pub struct ExportMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub year: String,
    pub comment: String,
    pub embed_artwork: bool,
}

#[derive(Debug, Clone)]
pub struct TransitionSummary {
    pub index: u32,
    pub from_track_id: i64,
    pub to_track_id: i64,
    pub bars: u32,
    pub preset: TransitionPreset,
    pub saved: bool,
    pub key_score: f64,
    pub tempo_delta: f64,
    pub beatmatched: bool,
}

#[derive(Debug, Clone)]
pub struct PlaylistDetail {
    pub info: PlaylistInfo,
    pub tracks: Vec<TrackInfo>,
    /// Trim of each entry, aligned with `tracks`.
    pub trims: Vec<TrimRange>,
    /// One per adjacent pair of analysed tracks; empty entries are omitted when a track is not
    /// analysed yet.
    pub transitions: Vec<TransitionSummary>,
    pub mix_duration_secs: f64,
    /// Sum of pairwise harmonic/tempo scores (Smart Reorder objective).
    pub flow_score: f64,
}

#[derive(Debug, Clone)]
pub struct ReorderResult {
    pub detail: PlaylistDetail,
    pub score_before: f64,
    pub score_after: f64,
    pub changed: bool,
}

/// Everything the transition editor needs.
#[derive(Debug, Clone)]
pub struct TransitionView {
    pub playlist_id: i64,
    pub index: u32,
    pub from_track: TrackInfo,
    pub to_track: TrackInfo,
    pub spec: TransitionSpec,
    pub saved: bool,
    /// Outgoing source time where the overlap starts.
    pub out_cue_secs: f64,
    /// Incoming source time aligned with the overlap start (after the slip offset).
    pub in_cue_secs: f64,
    /// Outgoing seconds per master beat.
    pub out_beat_period: f64,
    /// Incoming seconds per master beat (half/double-time aware).
    pub in_beat_period: f64,
    pub bpm_start: f64,
    pub bpm_end: f64,
    pub beatmatched: bool,
    pub overlap_secs: f64,
    pub key_score: f64,
    /// Both cue points sit on detected phrase lines (before the slip offset). The phrases line
    /// up while the slip is a multiple of `phrase_beats`.
    pub phrase_cues: bool,
    /// Incoming phrase length in beats.
    pub phrase_beats: i32,
    /// The outgoing track is mixed out where its outro starts.
    pub outro_cue: bool,
    /// Outgoing cue in use (beat index in the outgoing track), where Auto would put it, and
    /// whether it was placed by hand.
    pub out_cue_beat: i64,
    pub auto_out_cue_beat: i64,
    pub out_cue_fixed: bool,
    /// Range a hand-placed outgoing cue may take (beat indices; the overlap must fit).
    pub out_cue_min_beat: i64,
    pub out_cue_max_beat: i64,
    /// Outgoing beat grid, for placing the cue: beat `i` is at `first_beat + i * beat period`;
    /// bars start at `out_downbeat_phase + 4k`.
    pub out_first_beat: f64,
    pub out_downbeat_phase: u32,
    /// Outgoing phrase grid (bars from the first downbeat): length 0 when none was found.
    pub out_phrase_bars: u32,
    pub out_phrase_offset: u32,
    /// Both tracks have vocal data.
    pub vocal_checked: bool,
    /// Bars of the overlap in which both tracks sing.
    pub vocal_clash_bars: u32,
    /// Auto moved the cue points to keep the vocals apart.
    pub vocal_avoided: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportEventKind {
    Scanning,
    Added,
    Analyzing,
    Analyzed,
    Failed,
    Done,
}

#[derive(Debug, Clone)]
pub struct ImportEvent {
    pub kind: ImportEventKind,
    pub track_id: i64,
    pub path: String,
    pub message: String,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackMode {
    Idle,
    Audition,
    Playlist,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub mode: PlaybackMode,
    pub playing: bool,
    pub buffering: bool,
    pub finished: bool,
    pub playlist_id: i64,
    /// Transition being auditioned, or the one currently mixing in playlist mode; -1 if none.
    pub transition_index: i32,
    /// Progress through the overlap (0..1).
    pub overlap_progress: f64,
    pub track_index: i32,
    pub track_id: i64,
    pub track_position_secs: f64,
    pub track_duration_secs: f64,
    pub mix_position_secs: f64,
    pub mix_duration_secs: f64,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EngineInfo {
    pub available: bool,
    pub sample_rate: u32,
    pub channels: u32,
    pub device_name: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// 24-bit WAV.
    Wav,
    /// 24-bit FLAC.
    Flac,
    /// MP3, 320 kbps.
    Mp3,
    /// Ogg Opus, 160 kbps, 48 kHz.
    Opus,
}

#[derive(Debug, Clone)]
pub struct ExportEvent {
    pub progress: f64,
    pub done: bool,
    pub audio_path: Option<String>,
    pub cue_path: Option<String>,
    pub duration_secs: f64,
    pub error: Option<String>,
    /// Integrated loudness of the written file (LUFS), once done.
    pub loudness_lufs: Option<f64>,
    /// Gain applied by loudness normalising (dB).
    pub gain_db: f64,
}

#[derive(Debug, Clone)]
pub struct LibraryStats {
    pub track_count: u32,
    pub playlist_count: u32,
    pub data_dir: String,
}

// =================================================================================================
// Global state
// =================================================================================================

struct AuditionContext {
    out: PlanTrack,
    inc: PlanTrack,
}

struct AppState {
    db: Mutex<Db>,
    data_dir: PathBuf,
    covers_dir: PathBuf,
    engine: Mutex<Option<Arc<AudioEngine>>>,
    engine_error: Mutex<Option<String>>,
    audition: Mutex<Option<AuditionContext>>,
    events_generation: AtomicU64,
    export_cancel: AtomicBool,
    analysis_pool: rayon::ThreadPool,
    /// Energy profiles (from waveform peaks) per track, for Auto and silence-aware cues.
    profiles: Mutex<HashMap<i64, Arc<EnergyProfile>>>,
    /// Vocal envelopes per track, for the vocal-clash check.
    vocals: Mutex<HashMap<i64, Arc<VocalEnvelope>>>,
    /// Tracks whose vocal envelope is being computed in the background.
    vocal_jobs: Mutex<HashSet<i64>>,
}

static STATE: OnceLock<AppState> = OnceLock::new();

fn state() -> Result<&'static AppState> {
    STATE.get().ok_or_else(|| anyhow!("DJX is not initialised (call init_djx first)"))
}

fn with_db<T>(f: impl FnOnce(&mut Db) -> Result<T>) -> Result<T> {
    let st = state()?;
    let mut db = st.db.lock().map_err(|_| anyhow!("database lock poisoned"))?;
    f(&mut db)
}

fn engine() -> Result<Arc<AudioEngine>> {
    let st = state()?;
    let mut slot = st.engine.lock().map_err(|_| anyhow!("engine lock poisoned"))?;
    if let Some(e) = slot.as_ref() {
        return Ok(e.clone());
    }
    match AudioEngine::start() {
        Ok(e) => {
            let e = Arc::new(e);
            *slot = Some(e.clone());
            if let Ok(mut err) = st.engine_error.lock() {
                *err = None;
            }
            Ok(e)
        }
        Err(e) => {
            if let Ok(mut err) = st.engine_error.lock() {
                *err = Some(e.to_string());
            }
            Err(e)
        }
    }
}

fn existing_engine() -> Option<Arc<AudioEngine>> {
    state().ok()?.engine.lock().ok()?.clone()
}

#[frb(init)]
pub fn init_frb() {
    flutter_rust_bridge::setup_default_user_utils();
}

/// Open (or create) the library in `data_dir`. Safe to call again after a hot restart.
pub fn init_djx(data_dir: String) -> Result<LibraryStats> {
    if STATE.get().is_none() {
        let dir = PathBuf::from(&data_dir);
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let covers_dir = dir.join("covers");
        std::fs::create_dir_all(&covers_dir)?;
        let db = Db::open(&dir.join("djx.sqlite3"))?;
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 3);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("djx-analysis-{i}"))
            .build()?;
        let _ = STATE.set(AppState {
            db: Mutex::new(db),
            data_dir: dir,
            covers_dir,
            engine: Mutex::new(None),
            engine_error: Mutex::new(None),
            audition: Mutex::new(None),
            events_generation: AtomicU64::new(0),
            export_cancel: AtomicBool::new(false),
            analysis_pool: pool,
            profiles: Mutex::new(HashMap::new()),
            vocals: Mutex::new(HashMap::new()),
            vocal_jobs: Mutex::new(HashSet::new()),
        });
    }
    let st = state()?;
    with_db(|db| {
        Ok(LibraryStats {
            track_count: db.tracks()?.len() as u32,
            playlist_count: db.playlists()?.len() as u32,
            data_dir: st.data_dir.to_string_lossy().into_owned(),
        })
    })
}

#[frb(sync)]
pub fn supported_extensions() -> Vec<String> {
    decoder::SUPPORTED_EXTENSIONS.iter().map(|s| s.to_string()).collect()
}

// =================================================================================================
// Conversions
// =================================================================================================

fn track_info(r: &TrackRow) -> TrackInfo {
    TrackInfo {
        id: r.id,
        path: r.path.clone(),
        title: r.title.clone(),
        artist: r.artist.clone(),
        album: r.album.clone(),
        duration_secs: r.duration_secs,
        // Uncompressed audio is better known by its container (WAV/AIFF) than as "PCM".
        codec: if r.codec == "PCM" {
            Path::new(&r.path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| match e.to_ascii_lowercase().as_str() {
                    "aif" | "aifc" | "aiff" => "AIFF".to_string(),
                    "wave" | "wav" => "WAV".to_string(),
                    other => other.to_ascii_uppercase(),
                })
                .unwrap_or_else(|| r.codec.clone())
        } else {
            r.codec.clone()
        },
        bitrate_kbps: r.bitrate_kbps,
        sample_rate: r.sample_rate,
        channels: r.channels,
        cover_path: r.cover_path.clone().filter(|p| Path::new(p).is_file()),
        bpm: r.bpm,
        camelot: r.camelot.clone(),
        key_name: r.key_name.clone(),
        analysis: if r.analyzed {
            AnalysisState::Ready
        } else if r.analysis_error.is_some() {
            AnalysisState::Failed
        } else {
            AnalysisState::Pending
        },
        analysis_error: r.analysis_error.clone(),
    }
}

fn playlist_info(db: &Db, p: &PlaylistRow) -> PlaylistInfo {
    let mosaic = db
        .playlist_track_ids(p.id)
        .ok()
        .map(|ids| {
            ids.iter()
                .take(4)
                .filter_map(|&id| db.track(id).ok().flatten())
                .map(|t| t.cover_path.filter(|c| Path::new(c).is_file()))
                .collect()
        })
        .unwrap_or_default();
    PlaylistInfo {
        id: p.id,
        name: p.name.clone(),
        created_at: p.created_at,
        track_count: p.track_count,
        mix_enabled: p.mix_enabled,
        can_undo_reorder: p.can_undo_reorder,
        cover_path: p.cover_path.clone().filter(|c| Path::new(c).is_file()),
        mosaic,
    }
}

/// Artwork bytes for an exported mix: the custom cover, else a mosaic of the first songs.
fn playlist_artwork(db: &Db, playlist_id: i64) -> Option<Vec<u8>> {
    let info = playlist_info(db, &db.playlist(playlist_id).ok()??);
    if let Some(path) = info.cover_path {
        return std::fs::read(path).ok();
    }
    metadata::mosaic_jpeg(&info.mosaic, 600)
}

fn trim_for(db: &Db, playlist_id: i64, track_id: i64) -> Option<(f64, f64)> {
    db.trims(playlist_id).ok()?.get(&track_id).copied()
}

/// Timing of a track as an entry of `playlist_id` (its trim applied).
fn timing_in(db: &Db, playlist_id: i64, r: &TrackRow) -> Option<TrackTiming> {
    let t = timing(db, r)?;
    Some(match trim_for(db, playlist_id, r.id) {
        Some((a, b)) => t.with_trim(a, b),
        None => t,
    })
}

fn plan_track_in(db: &Db, playlist_id: i64, r: &TrackRow) -> Result<PlanTrack> {
    let mut p = plan_track(db, r)?;
    if let Some((a, b)) = trim_for(db, playlist_id, r.id) {
        p.timing = p.timing.with_trim(a, b);
    }
    Ok(p)
}

fn profile(db: &Db, track_id: i64) -> Option<Arc<EnergyProfile>> {
    let st = STATE.get()?;
    if let Some(p) = st.profiles.lock().ok()?.get(&track_id) {
        return Some(p.clone());
    }
    let peaks = db.peaks(track_id).ok()??;
    let p = Arc::new(EnergyProfile::from_peaks(peaks.rate, &peaks.low, &peaks.mid, &peaks.high));
    if let Ok(mut cache) = st.profiles.lock() {
        cache.insert(track_id, p.clone());
    }
    Some(p)
}

fn invalidate_profile(track_id: i64) {
    if let Some(st) = STATE.get() {
        if let Ok(mut cache) = st.profiles.lock() {
            cache.remove(&track_id);
        }
        if let Ok(mut cache) = st.vocals.lock() {
            cache.remove(&track_id);
        }
    }
}

fn vocals(db: &Db, track_id: i64) -> Option<Arc<VocalEnvelope>> {
    let st = STATE.get()?;
    if let Some(v) = st.vocals.lock().ok()?.get(&track_id) {
        return Some(v.clone());
    }
    let v = Arc::new(db.vocals(track_id).ok()??);
    if let Ok(mut cache) = st.vocals.lock() {
        cache.insert(track_id, v.clone());
    }
    Some(v)
}

/// Tracks analysed before vocal detection existed get their vocal envelope computed in the
/// background (one decode each), the first time a playlist containing them is opened.
fn ensure_vocals(db: &Db, track_ids: &[i64]) {
    let Some(st) = STATE.get() else { return };
    let Ok(missing) = db.missing_vocals(track_ids) else { return };
    for (id, path) in missing {
        let Ok(mut jobs) = st.vocal_jobs.lock() else { return };
        if !jobs.insert(id) {
            continue;
        }
        drop(jobs);
        st.analysis_pool.spawn(move || {
            let result = decoder::decode_file(Path::new(&path), ANALYSIS_RATE, Layout::Mono)
                .map(|a| analyzer::vocal_envelope(&a.samples, a.sample_rate));
            if let Ok(v) = result {
                let _ = with_db(|db| db.save_vocals(id, &v));
                invalidate_profile(id);
            }
            if let Some(st) = STATE.get() {
                if let Ok(mut jobs) = st.vocal_jobs.lock() {
                    jobs.remove(&id);
                }
            }
        });
    }
}

fn timing(db: &Db, r: &TrackRow) -> Option<TrackTiming> {
    if !r.analyzed || r.beat_period <= 0.0 {
        return None;
    }
    let t = TrackTiming {
        duration: r.duration_secs,
        bpm: r.bpm,
        period: r.beat_period,
        first_beat: r.first_beat,
        downbeat_phase: r.downbeat_phase as usize,
        camelot: r.camelot.clone(),
        loudness_db: r.loudness_db,
        content_start: 0.0,
        content_end: r.duration_secs,
        profile: None,
        phrases: None,
        vocals: None,
        play_start: 0.0,
        play_end: r.duration_secs,
    };
    let mut t = match profile(db, r.id) {
        Some(p) => t.with_profile(p),
        None => t,
    };
    t.vocals = vocals(db, r.id);
    Some(t)
}

fn plan_track(db: &Db, r: &TrackRow) -> Result<PlanTrack> {
    let t = timing(db, r).ok_or_else(|| anyhow!("\"{}\" has not been analysed yet", r.title))?;
    Ok(PlanTrack { track_id: r.id, path: r.path.clone(), title: r.title.clone(), artist: r.artist.clone(), timing: t })
}

/// Saved spec for a pair, or the Auto default.
fn spec_for(db: &Db, playlist_id: i64, from: &TrackRow, to: &TrackRow) -> Result<(TransitionSpec, bool)> {
    if let Some(s) = db.transition(playlist_id, from.id, to.id)? {
        return Ok((mix::sanitize_spec(s), true));
    }
    let (a, b) = (timing_in(db, playlist_id, from), timing_in(db, playlist_id, to));
    match (a, b) {
        (Some(a), Some(b)) => Ok((mix::default_spec(&a, &b), false)),
        _ => Ok((
            TransitionSpec {
                bars: 8,
                preset: TransitionPreset::Auto,
                incoming_offset_beats: 0,
                outgoing: mix::neutral_curves(),
                incoming: mix::neutral_curves(),
                out_cue_beat: None,
            },
            false,
        )),
    }
}

fn playlist_rows(db: &Db, playlist_id: i64) -> Result<Vec<TrackRow>> {
    let ids = db.playlist_track_ids(playlist_id)?;
    db.tracks_by_ids(&ids)
}

fn build_playlist_plan(db: &Db, playlist_id: i64) -> Result<MixPlan> {
    let rows = playlist_rows(db, playlist_id)?;
    if rows.is_empty() {
        bail!("playlist is empty");
    }
    let tracks = rows.iter().map(|r| plan_track_in(db, playlist_id, r)).collect::<Result<Vec<_>>>()?;
    let mix_enabled = db.playlist(playlist_id)?.map(|p| p.mix_enabled).unwrap_or(true);
    if !mix_enabled {
        return Ok(MixPlan::sequential(tracks));
    }
    let mut specs = Vec::new();
    for pair in rows.windows(2) {
        specs.push(spec_for(db, playlist_id, &pair[0], &pair[1])?.0);
    }
    Ok(MixPlan::playlist(tracks, specs))
}

fn playlist_detail(db: &Db, playlist_id: i64) -> Result<PlaylistDetail> {
    let info = db.playlist(playlist_id)?.ok_or_else(|| anyhow!("playlist {playlist_id} not found"))?;
    let rows = playlist_rows(db, playlist_id)?;
    let mut transitions = Vec::new();
    let mut flow = 0.0;
    for (i, pair) in rows.windows(2).enumerate() {
        let (spec, saved) = spec_for(db, playlist_id, &pair[0], &pair[1])?;
        let key_score = smart_reorder::camelot_score(&pair[0].camelot, &pair[1].camelot);
        let (tempo_delta, beatmatched) = match (timing_in(db, playlist_id, &pair[0]), timing_in(db, playlist_id, &pair[1])) {
            (Some(a), Some(b)) => (smart_reorder::tempo_distance(a.bpm, b.bpm), mix::tempo_match(&a, &b).matched),
            _ => (0.0, false),
        };
        flow += smart_reorder::transition_score(
            &ReorderTrack { camelot: pair[0].camelot.clone(), bpm: pair[0].bpm },
            &ReorderTrack { camelot: pair[1].camelot.clone(), bpm: pair[1].bpm },
        );
        transitions.push(TransitionSummary {
            index: i as u32,
            from_track_id: pair[0].id,
            to_track_id: pair[1].id,
            bars: spec.bars,
            preset: spec.preset,
            saved,
            key_score,
            tempo_delta,
            beatmatched,
        });
    }
    let mix_duration_secs = build_playlist_plan(db, playlist_id)
        .map(|p| p.total_duration())
        .unwrap_or_else(|_| rows.iter().map(|r| r.duration_secs).sum());
    Ok(PlaylistDetail {
        info: playlist_info(db, &info),
        tracks: rows.iter().map(track_info).collect(),
        trims: {
            let trims = db.trims(playlist_id)?;
            rows.iter()
                .map(|r| match trims.get(&r.id) {
                    Some(&(a, b)) => TrimRange { trimmed: true, start_secs: a, end_secs: b },
                    None => TrimRange { trimmed: false, start_secs: 0.0, end_secs: r.duration_secs },
                })
                .collect()
        },
        transitions,
        mix_duration_secs,
        flow_score: flow,
    })
}

// =================================================================================================
// Library import & analysis
// =================================================================================================

fn collect_audio_files(paths: &[String]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for p in paths {
        let path = PathBuf::from(p);
        if path.is_dir() {
            for entry in walkdir::WalkDir::new(&path).follow_links(true).into_iter().flatten() {
                if entry.file_type().is_file() && decoder::is_supported_path(entry.path()) {
                    files.push(entry.into_path());
                }
            }
        } else if path.is_file() && decoder::is_supported_path(&path) {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    files
}

fn file_stamp(path: &Path) -> (i64, i64) {
    match std::fs::metadata(path) {
        Ok(m) => {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            (m.len() as i64, mtime)
        }
        Err(_) => (0, 0),
    }
}

type EventFn = Arc<dyn Fn(ImportEvent) + Send + Sync>;

fn analyze_one(id: i64, path: &str) -> Result<()> {
    let audio = decoder::decode_file(Path::new(path), ANALYSIS_RATE, Layout::Mono)?;
    let result = analyzer::analyze(&audio.samples, audio.sample_rate);
    with_db(|db| db.save_analysis(id, &result, Some(&audio.codec)))?;
    invalidate_profile(id);
    Ok(())
}

/// Analyse every pending track on the analysis pool, reporting progress.
fn analyze_pending(emit: EventFn) -> Result<()> {
    let st = state()?;
    let pending = with_db(|db| db.tracks_needing_analysis())?;
    let total = pending.len() as u32;
    let done = Arc::new(AtomicU64::new(0));
    st.analysis_pool.install(|| {
        use rayon::prelude::*;
        pending.par_iter().for_each(|(id, path)| {
            emit(ImportEvent {
                kind: ImportEventKind::Analyzing,
                track_id: *id,
                path: path.clone(),
                message: String::new(),
                done: done.load(Ordering::Relaxed) as u32,
                total,
            });
            let res = std::panic::catch_unwind(|| analyze_one(*id, path))
                .unwrap_or_else(|_| Err(anyhow!("analysis crashed")));
            let n = done.fetch_add(1, Ordering::Relaxed) as u32 + 1;
            match res {
                Ok(()) => emit(ImportEvent {
                    kind: ImportEventKind::Analyzed,
                    track_id: *id,
                    path: path.clone(),
                    message: String::new(),
                    done: n,
                    total,
                }),
                Err(e) => {
                    let msg = format!("{e:#}");
                    let _ = with_db(|db| db.save_analysis_error(*id, &msg));
                    emit(ImportEvent { kind: ImportEventKind::Failed, track_id: *id, path: path.clone(), message: msg, done: n, total });
                }
            }
        });
    });
    Ok(())
}

fn sink_emitter(sink: StreamSink<ImportEvent>) -> EventFn {
    let sink = Mutex::new(sink);
    Arc::new(move |e: ImportEvent| {
        if let Ok(s) = sink.lock() {
            let _ = s.add(e);
        }
    })
}

/// Import audio files and/or folders (recursively), then analyse everything new or changed.
pub fn import_paths(paths: Vec<String>, sink: StreamSink<ImportEvent>) -> Result<()> {
    let st = state()?;
    let emit = sink_emitter(sink);
    let covers = st.covers_dir.clone();
    std::thread::Builder::new().name("djx-import".into()).spawn(move || {
        let files = collect_audio_files(&paths);
        let total = files.len() as u32;
        emit(ImportEvent {
            kind: ImportEventKind::Scanning,
            track_id: -1,
            path: String::new(),
            message: format!("{total} audio files found"),
            done: 0,
            total,
        });
        for (i, f) in files.iter().enumerate() {
            let meta = metadata::read_metadata(f, &covers);
            let (size, mtime) = file_stamp(f);
            let path = f.to_string_lossy().into_owned();
            match with_db(|db| db.upsert_track(&path, &meta, size, mtime)) {
                Ok((id, _)) => emit(ImportEvent {
                    kind: ImportEventKind::Added,
                    track_id: id,
                    path,
                    message: meta.title,
                    done: i as u32 + 1,
                    total,
                }),
                Err(e) => emit(ImportEvent {
                    kind: ImportEventKind::Failed,
                    track_id: -1,
                    path,
                    message: e.to_string(),
                    done: i as u32 + 1,
                    total,
                }),
            }
        }
        if let Err(e) = analyze_pending(emit.clone()) {
            emit(ImportEvent { kind: ImportEventKind::Failed, track_id: -1, path: String::new(), message: e.to_string(), done: 0, total: 0 });
        }
        emit(ImportEvent { kind: ImportEventKind::Done, track_id: -1, path: String::new(), message: String::new(), done: total, total });
    })?;
    Ok(())
}

/// Re-run analysis for one track (e.g. after a failure).
pub fn reanalyze_track(track_id: i64, sink: StreamSink<ImportEvent>) -> Result<()> {
    with_db(|db| db.mark_for_reanalysis(track_id))?;
    let emit = sink_emitter(sink);
    std::thread::spawn(move || {
        let _ = analyze_pending(emit.clone());
        emit(ImportEvent { kind: ImportEventKind::Done, track_id, path: String::new(), message: String::new(), done: 1, total: 1 });
    });
    Ok(())
}

pub fn list_tracks() -> Result<Vec<TrackInfo>> {
    with_db(|db| Ok(db.tracks()?.iter().map(track_info).collect()))
}

pub fn remove_track(track_id: i64) -> Result<()> {
    invalidate_profile(track_id);
    with_db(|db| db.delete_track(track_id))
}

pub fn get_waveform(track_id: i64) -> Result<WaveformData> {
    with_db(|db| {
        let t = db.track(track_id)?.ok_or_else(|| anyhow!("track {track_id} not found"))?;
        let peaks = db.peaks(track_id)?.ok_or_else(|| anyhow!("\"{}\" has not been analysed yet", t.title))?;
        let (beats, downbeats) = db.beats(track_id)?.unwrap_or_default();
        Ok(WaveformData {
            track_id,
            peaks_per_second: peaks.rate,
            low: peaks.low,
            mid: peaks.mid,
            high: peaks.high,
            beats,
            downbeats,
            duration_secs: t.duration_secs,
            bpm: t.bpm,
            beat_period: t.beat_period,
            first_beat: t.first_beat,
            vocal: db.vocals(track_id)?.map(|v| v.values).unwrap_or_default(),
            vocal_rate: analyzer::VOCAL_RATE,
        })
    })
}

// =================================================================================================
// Playlists
// =================================================================================================

pub fn list_playlists() -> Result<Vec<PlaylistInfo>> {
    with_db(|db| Ok(db.playlists()?.iter().map(|p| playlist_info(db, p)).collect()))
}

pub fn create_playlist(name: String) -> Result<PlaylistInfo> {
    with_db(|db| {
        let name = if name.trim().is_empty() { "New playlist".to_string() } else { name.trim().to_string() };
        let id = db.create_playlist(&name)?;
        Ok(playlist_info(db, &db.playlist(id)?.ok_or_else(|| anyhow!("playlist vanished"))?))
    })
}

pub fn rename_playlist(playlist_id: i64, name: String) -> Result<()> {
    with_db(|db| db.rename_playlist(playlist_id, name.trim()))
}

pub fn delete_playlist(playlist_id: i64) -> Result<()> {
    with_db(|db| db.delete_playlist(playlist_id))
}

pub fn set_mix_enabled(playlist_id: i64, enabled: bool) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.set_mix_enabled(playlist_id, enabled)?;
        playlist_detail(db, playlist_id)
    })
}

pub fn get_playlist(playlist_id: i64) -> Result<PlaylistDetail> {
    with_db(|db| {
        let detail = playlist_detail(db, playlist_id)?;
        ensure_vocals(db, &detail.tracks.iter().map(|t| t.id).collect::<Vec<_>>());
        Ok(detail)
    })
}

pub fn add_tracks_to_playlist(playlist_id: i64, track_ids: Vec<i64>) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.add_tracks(playlist_id, &track_ids)?;
        db.clear_undo(playlist_id)?;
        playlist_detail(db, playlist_id)
    })
}

pub fn remove_from_playlist(playlist_id: i64, position: u32) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.remove_track_at(playlist_id, position as usize)?;
        db.clear_undo(playlist_id)?;
        playlist_detail(db, playlist_id)
    })
}

pub fn move_in_playlist(playlist_id: i64, from: u32, to: u32) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.move_track(playlist_id, from as usize, to as usize)?;
        db.clear_undo(playlist_id)?;
        playlist_detail(db, playlist_id)
    })
}

/// Use an image file as the playlist's artwork (square-cropped and cached).
pub fn set_playlist_cover(playlist_id: i64, image_path: String) -> Result<PlaylistDetail> {
    let st = state()?;
    let bytes = std::fs::read(&image_path).with_context(|| format!("read {image_path}"))?;
    let stored = metadata::store_square_jpeg(&bytes, &st.covers_dir, 640, "playlist-")
        .ok_or_else(|| anyhow!("That file isn't an image DJX can read"))?;
    with_db(|db| {
        db.set_playlist_cover(playlist_id, Some(&stored.to_string_lossy()))?;
        playlist_detail(db, playlist_id)
    })
}

/// Go back to the automatic mosaic of the first songs' covers.
pub fn clear_playlist_cover(playlist_id: i64) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.set_playlist_cover(playlist_id, None)?;
        playlist_detail(db, playlist_id)
    })
}

/// Play only `start_secs..end_secs` of a song in this playlist (at least 4 s).
pub fn set_trim(playlist_id: i64, track_id: i64, start_secs: f64, end_secs: f64) -> Result<PlaylistDetail> {
    with_db(|db| {
        let t = db.track(track_id)?.ok_or_else(|| anyhow!("track {track_id} not found"))?;
        let start = start_secs.clamp(0.0, t.duration_secs);
        let end = end_secs.clamp(0.0, t.duration_secs);
        if end - start < 4.0 {
            bail!("A trimmed song needs at least 4 seconds");
        }
        if start <= 0.05 && end >= t.duration_secs - 0.05 {
            db.clear_trim(playlist_id, track_id)?;
        } else {
            db.set_trim(playlist_id, track_id, start, end)?;
        }
        playlist_detail(db, playlist_id)
    })
}

pub fn clear_trim(playlist_id: i64, track_id: i64) -> Result<PlaylistDetail> {
    with_db(|db| {
        db.clear_trim(playlist_id, track_id)?;
        playlist_detail(db, playlist_id)
    })
}

/// Harmonic + tempo re-sequencing. The previous order is kept for one-step undo.
pub fn smart_reorder_playlist(playlist_id: i64) -> Result<ReorderResult> {
    with_db(|db| {
        let rows = playlist_rows(db, playlist_id)?;
        let items: Vec<ReorderTrack> = rows.iter().map(|r| ReorderTrack { camelot: r.camelot.clone(), bpm: r.bpm }).collect();
        let w = smart_reorder::score_matrix(&items);
        let identity: Vec<usize> = (0..rows.len()).collect();
        let before = smart_reorder::path_score(&identity, &w);
        let order = smart_reorder::smart_reorder(&items);
        let after = smart_reorder::path_score(&order, &w);
        let changed = order != identity;
        if changed {
            let old: Vec<i64> = rows.iter().map(|r| r.id).collect();
            let new: Vec<i64> = order.iter().map(|&i| rows[i].id).collect();
            db.set_playlist_tracks(playlist_id, &new)?;
            db.save_undo(playlist_id, &old)?;
        }
        Ok(ReorderResult { detail: playlist_detail(db, playlist_id)?, score_before: before, score_after: after, changed })
    })
}

pub fn undo_smart_reorder(playlist_id: i64) -> Result<PlaylistDetail> {
    with_db(|db| {
        if let Some(old) = db.take_undo(playlist_id)? {
            let current = db.playlist_track_ids(playlist_id)?;
            // Only restore tracks still present; keep any that were added since.
            let mut restored: Vec<i64> = old.into_iter().filter(|t| current.contains(t)).collect();
            for t in current {
                if !restored.contains(&t) {
                    restored.push(t);
                }
            }
            db.set_playlist_tracks(playlist_id, &restored)?;
        }
        playlist_detail(db, playlist_id)
    })
}

// =================================================================================================
// Transitions
// =================================================================================================

fn pair_rows(db: &Db, playlist_id: i64, index: u32) -> Result<(TrackRow, TrackRow)> {
    let rows = playlist_rows(db, playlist_id)?;
    let i = index as usize;
    if i + 1 >= rows.len() {
        bail!("transition {index} does not exist in this playlist");
    }
    Ok((rows[i].clone(), rows[i + 1].clone()))
}

fn transition_view(db: &Db, playlist_id: i64, index: u32, spec: TransitionSpec, saved: bool) -> Result<TransitionView> {
    let (from, to) = pair_rows(db, playlist_id, index)?;
    let a = timing_in(db, playlist_id, &from).ok_or_else(|| anyhow!("\"{}\" has not been analysed yet", from.title))?;
    let b = timing_in(db, playlist_id, &to).ok_or_else(|| anyhow!("\"{}\" has not been analysed yet", to.title))?;
    let spec = mix::sanitize_spec(spec);
    let geo = TransitionGeometry::new(&a, &b, &spec, 0.0);
    let (min_beat, max_beat) = mix::out_cue_range(&a, geo.bars, 0.0);
    let fixed = spec.out_cue_beat.is_some();
    // Pull in vocal data for this pair if it is still missing.
    ensure_vocals(db, &[from.id, to.id]);
    Ok(TransitionView {
        playlist_id,
        index,
        from_track: track_info(&from),
        to_track: track_info(&to),
        spec,
        saved,
        out_cue_secs: geo.out_cue,
        in_cue_secs: geo.in_cue,
        out_beat_period: geo.p_out,
        in_beat_period: geo.p_in,
        bpm_start: geo.bpm_start,
        bpm_end: geo.bpm_end,
        beatmatched: geo.matched,
        overlap_secs: geo.duration_secs(),
        key_score: smart_reorder::camelot_score(&a.camelot, &b.camelot),
        phrase_cues: geo.phrase_cues,
        phrase_beats: geo.phrase_beats,
        outro_cue: geo.outro_cue,
        out_cue_beat: geo.out_cue_beat,
        auto_out_cue_beat: geo.auto_out_cue_beat,
        out_cue_fixed: fixed,
        out_cue_min_beat: min_beat,
        out_cue_max_beat: max_beat.max(min_beat),
        out_first_beat: a.first_beat,
        out_downbeat_phase: a.downbeat_phase as u32,
        out_phrase_bars: a.phrase_grid().map_or(0, |g| g.length as u32),
        out_phrase_offset: a.phrase_grid().map_or(0, |g| g.offset as u32),
        vocal_checked: geo.vocal.checked,
        vocal_clash_bars: geo.vocal.clash_bars,
        vocal_avoided: geo.vocal.avoided,
    })
}

pub fn get_transition(playlist_id: i64, index: u32) -> Result<TransitionView> {
    with_db(|db| {
        let (from, to) = pair_rows(db, playlist_id, index)?;
        let (spec, saved) = spec_for(db, playlist_id, &from, &to)?;
        transition_view(db, playlist_id, index, spec, saved)
    })
}

/// Geometry for an unsaved spec (live editing: bar count / slip changes).
pub fn preview_transition(playlist_id: i64, index: u32, spec: TransitionSpec) -> Result<TransitionView> {
    with_db(|db| transition_view(db, playlist_id, index, spec, false))
}

/// Curves for a preset (Auto/Fade/Rise) calibrated to this pair.
#[frb(sync)]
pub fn build_preset(
    playlist_id: i64,
    index: u32,
    preset: TransitionPreset,
    bars: u32,
    incoming_offset_beats: i32,
    out_cue_beat: Option<i64>,
) -> Result<TransitionSpec> {
    with_db(|db| {
        let (from, to) = pair_rows(db, playlist_id, index)?;
        let a = timing_in(db, playlist_id, &from).ok_or_else(|| anyhow!("track not analysed"))?;
        let b = timing_in(db, playlist_id, &to).ok_or_else(|| anyhow!("track not analysed"))?;
        Ok(mix::build_spec_at(preset, &a, &b, bars, incoming_offset_beats, out_cue_beat))
    })
}

pub fn save_transition(playlist_id: i64, index: u32, spec: TransitionSpec) -> Result<TransitionView> {
    with_db(|db| {
        let (from, to) = pair_rows(db, playlist_id, index)?;
        let spec = mix::sanitize_spec(spec);
        db.save_transition(playlist_id, from.id, to.id, &spec)?;
        transition_view(db, playlist_id, index, spec, true)
    })
}

pub fn reset_transition(playlist_id: i64, index: u32) -> Result<TransitionView> {
    with_db(|db| {
        let (from, to) = pair_rows(db, playlist_id, index)?;
        db.delete_transition(playlist_id, from.id, to.id)?;
        let (spec, saved) = spec_for(db, playlist_id, &from, &to)?;
        transition_view(db, playlist_id, index, spec, saved)
    })
}

// =================================================================================================
// Playback
// =================================================================================================

pub fn engine_info() -> EngineInfo {
    match engine() {
        Ok(e) => EngineInfo {
            available: true,
            sample_rate: e.sample_rate(),
            channels: e.channels() as u32,
            device_name: e.device_name().to_string(),
            error: None,
        },
        Err(err) => EngineInfo { available: false, sample_rate: 0, channels: 0, device_name: String::new(), error: Some(err.to_string()) },
    }
}

/// Loop the overlap of transition `index` with `spec` (unsaved edits allowed).
pub fn audition_transition(playlist_id: i64, index: u32, spec: TransitionSpec, start_progress: f64) -> Result<()> {
    let eng = engine()?;
    let (out, inc) = with_db(|db| {
        let (from, to) = pair_rows(db, playlist_id, index)?;
        Ok((plan_track_in(db, playlist_id, &from)?, plan_track_in(db, playlist_id, &to)?))
    })?;
    let plan = Arc::new(MixPlan::audition(out.clone(), inc.clone(), spec));
    let beats = plan.transitions[0].geo.beats;
    if let Ok(mut a) = state()?.audition.lock() {
        *a = Some(AuditionContext { out, inc });
    }
    eng.load(
        EngineMode::Audition,
        playlist_id,
        index as i64,
        plan,
        Cursor { segment: 0, local: start_progress.clamp(0.0, 0.999) * beats },
        true,
    )
}

/// Hot-swap curves / slip / bars of the running audition without interrupting playback.
#[frb(sync)]
pub fn update_audition(spec: TransitionSpec) -> Result<()> {
    let Some(eng) = existing_engine() else { return Ok(()) };
    let guard = state()?.audition.lock().map_err(|_| anyhow!("lock poisoned"))?;
    let Some(ctx) = guard.as_ref() else { return Ok(()) };
    if eng.status().mode != EngineMode::Audition {
        return Ok(());
    }
    eng.update_plan(Arc::new(MixPlan::audition(ctx.out.clone(), ctx.inc.clone(), spec)))
}

/// Play the whole playlist as one continuous mix, starting where track `start_index` enters.
pub fn play_playlist(playlist_id: i64, start_index: u32) -> Result<()> {
    let eng = engine()?;
    let plan = Arc::new(with_db(|db| build_playlist_plan(db, playlist_id))?);
    let cursor = plan.cursor_for_track(start_index as usize);
    eng.load(EngineMode::Playlist, playlist_id, -1, plan, cursor, true)
}

/// Play one song between two points (trim preview). Reported as playlist playback with
/// `playlist_id == -1`.
pub fn preview_range(track_id: i64, start_secs: f64, end_secs: f64) -> Result<()> {
    let eng = engine()?;
    let track = with_db(|db| {
        let row = db.track(track_id)?.ok_or_else(|| anyhow!("track {track_id} not found"))?;
        let mut t = plan_track(db, &row)?;
        t.timing = t.timing.with_trim(start_secs, end_secs);
        Ok(t)
    })?;
    let plan = Arc::new(MixPlan::sequential(vec![track]));
    eng.load(EngineMode::Playlist, -1, -1, plan, Cursor { segment: 0, local: start_secs.max(0.0) }, true)
}

/// Jump to the next (`delta > 0`) or previous song of the playing mix. "Previous" restarts the
/// current song first when more than 3 s of it have played.
#[frb(sync)]
pub fn playback_skip(delta: i32) -> Result<()> {
    let Some(eng) = existing_engine() else { return Ok(()) };
    let s = eng.status();
    let (Some(plan), Some(pos)) = (s.plan.as_ref(), s.position) else { return Ok(()) };
    if s.mode != EngineMode::Playlist {
        return Ok(());
    }
    let starts = plan.track_start_times();
    let current = pos.track.min(starts.len().saturating_sub(1));
    let target = if delta < 0 && pos.mix_secs - starts[current] > 3.0 {
        current as i64
    } else {
        current as i64 + delta as i64
    };
    if target < 0 || target as usize >= starts.len() {
        return Ok(());
    }
    eng.seek_mix(starts[target as usize])
}

#[frb(sync)]
pub fn playback_play() -> Result<()> {
    match existing_engine() {
        Some(e) => e.play(),
        None => Ok(()),
    }
}

#[frb(sync)]
pub fn playback_pause() -> Result<()> {
    match existing_engine() {
        Some(e) => e.pause(),
        None => Ok(()),
    }
}

#[frb(sync)]
pub fn playback_toggle() -> Result<bool> {
    let Some(e) = existing_engine() else { return Ok(false) };
    let s = e.status();
    if s.playing {
        e.pause()?;
        Ok(false)
    } else {
        e.play()?;
        Ok(s.mode != EngineMode::Idle)
    }
}

#[frb(sync)]
pub fn playback_stop() -> Result<()> {
    match existing_engine() {
        Some(e) => e.stop(),
        None => Ok(()),
    }
}

/// Audition: position within the overlap (0..1). Playlist: fraction of the whole mix.
#[frb(sync)]
pub fn playback_seek_progress(progress: f64) -> Result<()> {
    match existing_engine() {
        Some(e) => e.seek_progress(progress),
        None => Ok(()),
    }
}

#[frb(sync)]
pub fn playback_seek_mix(seconds: f64) -> Result<()> {
    match existing_engine() {
        Some(e) => e.seek_mix(seconds),
        None => Ok(()),
    }
}

fn playback_state() -> PlaybackState {
    let idle = PlaybackState {
        mode: PlaybackMode::Idle,
        playing: false,
        buffering: false,
        finished: false,
        playlist_id: -1,
        transition_index: -1,
        overlap_progress: 0.0,
        track_index: -1,
        track_id: -1,
        track_position_secs: 0.0,
        track_duration_secs: 0.0,
        mix_position_secs: 0.0,
        mix_duration_secs: 0.0,
        error: state().ok().and_then(|s| s.engine_error.lock().ok().and_then(|e| e.clone())),
    };
    let Some(eng) = existing_engine() else { return idle };
    let s = eng.status();
    let mode = match s.mode {
        EngineMode::Idle => PlaybackMode::Idle,
        EngineMode::Audition => PlaybackMode::Audition,
        EngineMode::Playlist => PlaybackMode::Playlist,
    };
    let mut out = PlaybackState {
        mode,
        playing: s.playing,
        buffering: s.buffering,
        finished: s.finished,
        playlist_id: s.playlist_id,
        error: s.error.clone(),
        ..idle
    };
    if let (Some(plan), Some(pos)) = (s.plan.as_ref(), s.position) {
        out.track_index = pos.track as i32;
        if let Some(t) = plan.tracks.get(pos.track) {
            out.track_id = t.track_id;
            out.track_duration_secs = t.timing.duration;
        }
        out.track_position_secs = pos.track_secs;
        out.overlap_progress = pos.overlap_progress;
        out.mix_position_secs = pos.mix_secs;
        out.mix_duration_secs = plan.total_duration();
        out.transition_index = match mode {
            PlaybackMode::Audition => s.transition_index as i32,
            _ => pos.transition.map(|t| t as i32).unwrap_or(-1),
        };
    }
    out
}

/// ~60 Hz playback state stream (playhead, mode, errors). Starting a new stream ends the old one.
pub fn playback_events(sink: StreamSink<PlaybackState>) -> Result<()> {
    let st = state()?;
    let generation = st.events_generation.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::Builder::new().name("djx-events".into()).spawn(move || {
        let mut last: Option<PlaybackState> = None;
        loop {
            if st.events_generation.load(Ordering::SeqCst) != generation {
                break;
            }
            let s = playback_state();
            if last.as_ref() != Some(&s) {
                if sink.add(s.clone()).is_err() {
                    break;
                }
                last = Some(s);
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    })?;
    Ok(())
}

/// End the current [`playback_events`] stream; the Dart stream completes.
#[frb(sync)]
pub fn stop_playback_events() {
    if let Ok(st) = state() {
        st.events_generation.fetch_add(1, Ordering::SeqCst);
    }
}

// =================================================================================================
// Export
// =================================================================================================

/// Render the playlist mix offline to 24-bit WAV/FLAC, MP3 or Opus with a .cue sheet next to it.
/// `sample_rate` 0 means 44.1 kHz (Opus is always 48 kHz; MP3 is 44.1 or 48 kHz).
/// `normalize_loudness` renders twice: measure, then write at −14 LUFS (peaks kept ≤ −1 dBTP).
pub fn export_mix(
    playlist_id: i64,
    output_path: String,
    format: ExportFormat,
    sample_rate: u32,
    normalize_loudness: bool,
    metadata: ExportMetadata,
    sink: StreamSink<ExportEvent>,
) -> Result<()> {
    let st = state()?;
    let (plan, tags) = with_db(|db| {
        let name = db.playlist(playlist_id)?.map(|p| p.name).unwrap_or_else(|| "DJX Mix".into());
        let pick = |v: &str, fallback: &str| if v.trim().is_empty() { fallback.to_string() } else { v.trim().to_string() };
        let tags = exporter::MixTags {
            title: pick(&metadata.title, &name),
            artist: metadata.artist.trim().to_string(),
            album: pick(&metadata.album, &name),
            genre: metadata.genre.trim().to_string(),
            year: metadata.year.trim().to_string(),
            comment: metadata.comment.clone(),
            cover: if metadata.embed_artwork { playlist_artwork(db, playlist_id) } else { None },
        };
        Ok((build_playlist_plan(db, playlist_id)?, tags))
    })?;
    let rate = if sample_rate == 0 { 44_100 } else { sample_rate.clamp(22_050, 192_000) };
    let fmt = match format {
        ExportFormat::Wav => MixFormat::Wav24,
        ExportFormat::Flac => MixFormat::Flac24,
        ExportFormat::Mp3 => MixFormat::Mp3,
        ExportFormat::Opus => MixFormat::Opus,
    };
    let mut path = PathBuf::from(output_path);
    let ext = fmt.extension();
    if path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()) != Some(ext.to_string()) {
        path.set_extension(ext);
    }
    let options = exporter::ExportOptions { format: fmt, sample_rate: rate, normalize: normalize_loudness };
    st.export_cancel.store(false, Ordering::SeqCst);
    std::thread::Builder::new().name("djx-export".into()).spawn(move || {
        let progress = |p: f64| ExportEvent {
            progress: p,
            done: false,
            audio_path: None,
            cue_path: None,
            duration_secs: 0.0,
            error: None,
            loudness_lufs: None,
            gain_db: 0.0,
        };
        let result = exporter::export_mix(Arc::new(plan), &path, options, &tags, |p| {
            let _ = sink.add(progress(p));
            !st.export_cancel.load(Ordering::SeqCst)
        });
        let event = match result {
            Ok(o) => ExportEvent {
                progress: 1.0,
                done: true,
                audio_path: Some(o.audio_path.to_string_lossy().into_owned()),
                cue_path: Some(o.cue_path.to_string_lossy().into_owned()),
                duration_secs: o.duration_secs,
                error: None,
                loudness_lufs: o.loudness_lufs,
                gain_db: o.gain_db,
            },
            Err(e) => ExportEvent { done: true, error: Some(format!("{e:#}")), ..progress(0.0) },
        };
        let _ = sink.add(event);
    })?;
    Ok(())
}

/// The credit line written under the comment of every export.
#[frb(sync)]
pub fn export_credit() -> String {
    exporter::CREDIT.to_string()
}

#[frb(sync)]
pub fn cancel_export() {
    if let Ok(st) = state() {
        st.export_cancel.store(true, Ordering::SeqCst);
    }
}
