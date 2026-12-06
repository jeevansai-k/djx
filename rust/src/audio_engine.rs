//! Real-time playback engine.
//!
//! Three threads:
//! * **output** owns the `cpal` stream. Its callback only pops samples from a lock-free SPSC ring
//!   (`rtrb`) and converts them to the device format: no locks, no allocation.
//! * **render** owns the [`MixRenderer`], applies commands (load/seek/hot-swap curves/play/pause)
//!   and keeps the ring topped up, mapping consumed frames back to timeline positions.
//! * **loader** decodes tracks off the render path with a small LRU cache, so the next track of a
//!   playlist is ready before its transition starts.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};

use crate::decoder::{decode_file, DecodedAudio, Layout};
use crate::mix::{Cursor, MixPlan, MixRenderer, RenderOutcome, RenderPosition, TrackProvider};

/// What the engine is playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EngineMode {
    #[default]
    Idle,
    Audition,
    Playlist,
}

/// Snapshot published by the render thread.
#[derive(Debug, Clone, Default)]
pub struct EngineStatus {
    pub mode: EngineMode,
    pub playing: bool,
    pub buffering: bool,
    pub finished: bool,
    pub playlist_id: i64,
    pub transition_index: i64,
    pub plan: Option<Arc<MixPlan>>,
    pub position: Option<RenderPosition>,
    pub error: Option<String>,
    pub underruns: u64,
}

enum Command {
    Load { mode: EngineMode, playlist_id: i64, transition_index: i64, plan: Arc<MixPlan>, cursor: Cursor, play: bool },
    UpdatePlan(Arc<MixPlan>),
    Play,
    Pause,
    Stop,
    Seek(Cursor),
    SeekMix(f64),
    SeekProgress(f64),
    Loaded { generation: u64, index: usize, result: std::result::Result<Arc<DecodedAudio>, String> },
    Shutdown,
}

struct LoadRequest {
    generation: u64,
    index: usize,
    path: String,
}

/// State shared with the audio callback; atomics only.
struct Shared {
    paused: AtomicBool,
    flush_req: AtomicU64,
    flush_ack: AtomicU64,
    /// Frames popped from the ring (played or flushed).
    consumed: AtomicU64,
    /// Device latency (callback -> speaker) reported by the backend, in frames.
    latency_frames: AtomicU64,
    underruns: AtomicU64,
    stream_error: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            paused: AtomicBool::new(true),
            flush_req: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
            latency_frames: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            stream_error: AtomicBool::new(false),
        }
    }
}

/// Short gain ramp used for every start/stop/jump so nothing ever clicks.
const DECLICK_SECS: f64 = 0.008;

/// State owned by the audio callback alone (never shared, never locked).
struct CallbackState {
    gain: f32,
    step: f32,
    fade_frames: u32,
    /// Pending flush: request id and frames of fade-out still to play.
    flushing: Option<(u64, u32)>,
}

impl CallbackState {
    fn new(sample_rate: u32) -> Self {
        let fade_frames = ((sample_rate as f64 * DECLICK_SECS) as u32).max(16);
        Self { gain: 0.0, step: 1.0 / fade_frames as f32, fade_frames, flushing: None }
    }
}

pub struct AudioEngine {
    cmd: Sender<Command>,
    status: Arc<Mutex<EngineStatus>>,
    sample_rate: u32,
    channels: u16,
    device_name: String,
    shutdown_output: Sender<()>,
    threads: Vec<JoinHandle<()>>,
}

impl AudioEngine {
    /// Open the default output device and start the engine threads.
    pub fn start() -> Result<AudioEngine> {
        let shared = Arc::new(Shared::new());
        let (ready_tx, ready_rx) = bounded::<std::result::Result<(u32, u16, String, rtrb::Producer<f32>), String>>(1);
        let (shutdown_tx, shutdown_rx) = bounded::<()>(1);
        let out_shared = shared.clone();
        let output = std::thread::Builder::new().name("djx-output".into()).spawn(move || {
            match open_stream(out_shared) {
                Ok((stream, rate, channels, name, producer)) => {
                    let _ = ready_tx.send(Ok((rate, channels, name, producer)));
                    let _ = shutdown_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            }
        })?;
        let (rate, channels, device_name, producer) = ready_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| anyhow!("audio device did not respond"))?
            .map_err(|e| anyhow!("no audio output: {e}"))?;

        let (cmd_tx, cmd_rx) = unbounded::<Command>();
        let (load_tx, load_rx) = unbounded::<LoadRequest>();
        let status = Arc::new(Mutex::new(EngineStatus { transition_index: -1, ..Default::default() }));

        let loader_cmd = cmd_tx.clone();
        let loader = std::thread::Builder::new()
            .name("djx-loader".into())
            .spawn(move || loader_thread(rate, load_rx, loader_cmd))?;

        let render_status = status.clone();
        let render = std::thread::Builder::new().name("djx-render".into()).spawn(move || {
            RenderThread::new(rate, producer, shared, cmd_rx, load_tx, render_status).run()
        })?;

        Ok(AudioEngine {
            cmd: cmd_tx,
            status,
            sample_rate: rate,
            channels,
            device_name,
            shutdown_output: shutdown_tx,
            threads: vec![output, loader, render],
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn status(&self) -> EngineStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn send(&self, c: Command) -> Result<()> {
        self.cmd.send(c).map_err(|_| anyhow!("audio engine stopped"))
    }

    pub fn load(
        &self,
        mode: EngineMode,
        playlist_id: i64,
        transition_index: i64,
        plan: Arc<MixPlan>,
        cursor: Cursor,
        play: bool,
    ) -> Result<()> {
        self.send(Command::Load { mode, playlist_id, transition_index, plan, cursor, play })
    }

    pub fn update_plan(&self, plan: Arc<MixPlan>) -> Result<()> {
        self.send(Command::UpdatePlan(plan))
    }

    pub fn play(&self) -> Result<()> {
        self.send(Command::Play)
    }

    pub fn pause(&self) -> Result<()> {
        self.send(Command::Pause)
    }

    pub fn stop(&self) -> Result<()> {
        self.send(Command::Stop)
    }

    pub fn seek(&self, cursor: Cursor) -> Result<()> {
        self.send(Command::Seek(cursor))
    }

    pub fn seek_mix(&self, secs: f64) -> Result<()> {
        self.send(Command::SeekMix(secs))
    }

    pub fn seek_progress(&self, progress: f64) -> Result<()> {
        self.send(Command::SeekProgress(progress))
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.cmd.send(Command::Shutdown);
        let _ = self.shutdown_output.send(());
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Output stream
// ------------------------------------------------------------------------------------------------

type StreamParts = (cpal::Stream, u32, u16, String, rtrb::Producer<f32>);

fn open_stream(shared: Arc<Shared>) -> Result<StreamParts> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or_else(|| anyhow!("no default output device"))?;
    let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "Default output".into());
    let supported = device.default_output_config()?;
    let rate = supported.sample_rate();
    let channels = supported.channels();
    let format = supported.sample_format();
    let config = supported.config();

    // ~85 ms of stereo audio between the render thread and the device.
    let capacity = ((rate as usize * 85 / 1000).next_power_of_two()).max(2048) * 2;
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);

    macro_rules! build {
        ($t:ty) => {{
            let mut consumer = consumer;
            let cb_shared = shared.clone();
            let err_shared = shared.clone();
            let ch = channels as usize;
            let mut state = CallbackState::new(rate);
            let sr = rate as f64;
            device.build_output_stream::<$t, _, _>(
                config.clone(),
                move |data: &mut [$t], info: &cpal::OutputCallbackInfo| {
                    // Latency only matters (and is only stable) while audio is flowing; freezing it
                    // while paused keeps the reported position still.
                    if !cb_shared.paused.load(Ordering::Relaxed) {
                        let ts = info.timestamp();
                        let latency = ts.playback.duration_since(ts.callback).as_secs_f64().min(1.0);
                        cb_shared.latency_frames.store((latency * sr) as u64, Ordering::Relaxed);
                    }
                    write_output(data, ch, &mut consumer, &cb_shared, &mut state)
                },
                move |_err| err_shared.stream_error.store(true, Ordering::Relaxed),
                None,
            )?
        }};
    }
    let stream = match format {
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::F64 => build!(f64),
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::U8 => build!(u8),
        other => return Err(anyhow!("unsupported device sample format {other:?}")),
    };
    stream.play()?;
    Ok((stream, rate, channels, name, producer))
}

#[inline]
fn pop_frame(consumer: &mut rtrb::Consumer<f32>) -> Option<(f32, f32)> {
    if consumer.slots() < 2 {
        return None;
    }
    let l = consumer.pop().ok()?;
    let r = consumer.pop().ok()?;
    Some((l, r))
}

#[inline]
fn put_frame<T: cpal::SizedSample + cpal::FromSample<f32>>(frame: &mut [T], l: f32, r: f32) {
    let conv = |v: f32| <T as cpal::FromSample<f32>>::from_sample_(v);
    if frame.len() == 1 {
        frame[0] = conv(0.5 * (l + r));
    } else {
        frame[0] = conv(l);
        frame[1] = conv(r);
        let silence = conv(0.0);
        for s in frame.iter_mut().skip(2) {
            *s = silence;
        }
    }
}

/// The real-time callback: pop interleaved stereo, convert, never block or allocate.
///
/// Every discontinuity is de-clicked with an 8 ms gain ramp: pause fades out (then stops
/// consuming), resume fades in, a flush (seek / new program / stop) first plays the queued audio
/// out with a fade before dropping the rest, and audio after an underrun fades back in.
fn write_output<T>(
    data: &mut [T],
    channels: usize,
    consumer: &mut rtrb::Consumer<f32>,
    shared: &Shared,
    st: &mut CallbackState,
) where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    if channels == 0 {
        return;
    }
    let req = shared.flush_req.load(Ordering::Acquire);
    if st.flushing.is_none() && req != shared.flush_ack.load(Ordering::Relaxed) {
        let fade = if st.gain > 0.0 { st.fade_frames } else { 0 };
        st.flushing = Some((req, fade));
    }
    let paused = shared.paused.load(Ordering::Relaxed);
    let mut consumed = 0u64;
    let mut underrun = false;
    for frame in data.chunks_mut(channels) {
        if let Some((id, left)) = st.flushing {
            if left > 0 {
                let (l, r) = match pop_frame(consumer) {
                    Some(f) => {
                        consumed += 1;
                        f
                    }
                    None => (0.0, 0.0),
                };
                let g = st.gain * left as f32 / st.fade_frames as f32;
                put_frame(frame, l * g, r * g);
                st.flushing = Some((id, left - 1));
                continue;
            }
            let n = consumer.slots() & !1;
            if let Ok(chunk) = consumer.read_chunk(n) {
                chunk.commit_all();
            }
            consumed += (n / 2) as u64;
            st.gain = 0.0;
            st.flushing = None;
            shared.flush_ack.store(id, Ordering::Release);
            put_frame(frame, 0.0, 0.0);
            continue;
        }
        if paused {
            st.gain = (st.gain - st.step).max(0.0);
            if st.gain <= 0.0 {
                put_frame(frame, 0.0, 0.0);
                continue;
            }
        } else if st.gain < 1.0 {
            st.gain = (st.gain + st.step).min(1.0);
        }
        match pop_frame(consumer) {
            Some((l, r)) => {
                consumed += 1;
                put_frame(frame, l * st.gain, r * st.gain);
            }
            None => {
                underrun = true;
                // Whatever arrives next fades in instead of starting with a step.
                st.gain = 0.0;
                put_frame(frame, 0.0, 0.0);
            }
        }
    }
    if underrun && !paused {
        shared.underruns.fetch_add(1, Ordering::Relaxed);
    }
    shared.consumed.fetch_add(consumed, Ordering::Relaxed);
}

// ------------------------------------------------------------------------------------------------
// Loader
// ------------------------------------------------------------------------------------------------

const DECODE_CACHE: usize = 3;

fn loader_thread(rate: u32, rx: Receiver<LoadRequest>, tx: Sender<Command>) {
    let mut cache: VecDeque<(String, Arc<DecodedAudio>)> = VecDeque::new();
    while let Ok(req) = rx.recv() {
        let result = if let Some(pos) = cache.iter().position(|(p, _)| *p == req.path) {
            let entry = cache.remove(pos).expect("position is valid");
            let audio = entry.1.clone();
            cache.push_back(entry);
            Ok(audio)
        } else {
            match decode_file(Path::new(&req.path), rate, Layout::Stereo) {
                Ok(audio) => {
                    let audio = Arc::new(audio);
                    cache.push_back((req.path.clone(), audio.clone()));
                    while cache.len() > DECODE_CACHE {
                        cache.pop_front();
                    }
                    Ok(audio)
                }
                Err(e) => Err(format!("{}: {e}", req.path)),
            }
        };
        if tx.send(Command::Loaded { generation: req.generation, index: req.index, result }).is_err() {
            break;
        }
    }
}

/// Track provider backed by asynchronous loads.
struct EngineProvider {
    generation: u64,
    plan: Option<Arc<MixPlan>>,
    loaded: HashMap<usize, Arc<DecodedAudio>>,
    pending: HashSet<usize>,
    failed: Option<String>,
    load_tx: Sender<LoadRequest>,
}

impl EngineProvider {
    fn reset(&mut self, plan: Arc<MixPlan>) {
        // Keep already decoded tracks whose path is unchanged.
        let old = self.plan.take();
        let mut keep = HashMap::new();
        if let Some(old) = old {
            for (i, audio) in self.loaded.drain() {
                if let Some(old_track) = old.tracks.get(i) {
                    if let Some(j) = plan.tracks.iter().position(|t| t.path == old_track.path) {
                        keep.insert(j, audio);
                    }
                }
            }
        }
        self.generation += 1;
        self.loaded = keep;
        self.pending.clear();
        self.failed = None;
        self.plan = Some(plan);
    }

    fn request(&mut self, index: usize) {
        if self.loaded.contains_key(&index) || self.pending.contains(&index) {
            return;
        }
        let Some(plan) = &self.plan else { return };
        let Some(track) = plan.tracks.get(index) else { return };
        self.pending.insert(index);
        let _ = self.load_tx.send(LoadRequest { generation: self.generation, index, path: track.path.clone() });
    }
}

impl TrackProvider for EngineProvider {
    fn audio(&mut self, index: usize) -> Option<Arc<DecodedAudio>> {
        match self.loaded.get(&index) {
            Some(a) => Some(a.clone()),
            None => {
                self.request(index);
                None
            }
        }
    }

    fn want(&mut self, indices: &[usize]) {
        for &i in indices {
            self.request(i);
        }
        if self.loaded.len() > 3 {
            self.loaded.retain(|i, _| indices.contains(i));
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Render thread
// ------------------------------------------------------------------------------------------------

/// Frames `start..end` written to the ring cover the timeline from `position` to `end_position`.
struct Marker {
    start: u64,
    end: u64,
    position: RenderPosition,
    end_position: RenderPosition,
}

/// Linear interpolation inside one rendered chunk (sub-chunk playhead precision).
fn lerp_position(a: &RenderPosition, b: &RenderPosition, t: f64) -> RenderPosition {
    let t = t.clamp(0.0, 1.0);
    let l = |x: f64, y: f64| x + (y - x) * t;
    let mut p = *a;
    p.mix_secs = l(a.mix_secs, b.mix_secs);
    if a.cursor.segment == b.cursor.segment {
        p.cursor.local = l(a.cursor.local, b.cursor.local);
        if a.track == b.track {
            p.track_secs = l(a.track_secs, b.track_secs);
        }
        // A loop wrap inside the chunk keeps the start value rather than sweeping backwards.
        if b.overlap_progress >= a.overlap_progress {
            p.overlap_progress = l(a.overlap_progress, b.overlap_progress);
        }
    }
    p
}

struct RenderThread {
    rate: u32,
    producer: rtrb::Producer<f32>,
    shared: Arc<Shared>,
    cmd_rx: Receiver<Command>,
    provider: EngineProvider,
    status: Arc<Mutex<EngineStatus>>,
    renderer: Option<MixRenderer>,
    mode: EngineMode,
    playlist_id: i64,
    transition_index: i64,
    playing: bool,
    buffering: bool,
    finished: bool,
    error: Option<String>,
    written: u64,
    markers: VecDeque<Marker>,
    last_position: Option<RenderPosition>,
    buf: Vec<f32>,
    /// Consumed-frame count at the moment of pausing.
    paused_at: u64,
}

impl RenderThread {
    fn new(
        rate: u32,
        producer: rtrb::Producer<f32>,
        shared: Arc<Shared>,
        cmd_rx: Receiver<Command>,
        load_tx: Sender<LoadRequest>,
        status: Arc<Mutex<EngineStatus>>,
    ) -> Self {
        Self {
            rate,
            producer,
            shared,
            cmd_rx,
            provider: EngineProvider {
                generation: 0,
                plan: None,
                loaded: HashMap::new(),
                pending: HashSet::new(),
                failed: None,
                load_tx,
            },
            status,
            renderer: None,
            mode: EngineMode::Idle,
            playlist_id: 0,
            transition_index: -1,
            playing: false,
            buffering: false,
            finished: false,
            error: None,
            written: 0,
            markers: VecDeque::new(),
            last_position: None,
            buf: Vec::new(),
            paused_at: 0,
        }
    }

    /// Drop everything queued for the device and wait for the callback to confirm.
    fn flush(&mut self) {
        let req = self.shared.flush_req.fetch_add(1, Ordering::AcqRel) + 1;
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        while self.shared.flush_ack.load(Ordering::Acquire) != req && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.shared.flush_ack.load(Ordering::Acquire) != req {
            // The stream is not running; drain from this side is impossible (SPSC), so just
            // acknowledge to keep counters consistent.
            self.shared.flush_ack.store(req, Ordering::Release);
        }
        self.written = self.shared.consumed.load(Ordering::Acquire) + (self.producer_len() / 2) as u64;
        self.markers.clear();
    }

    fn producer_len(&self) -> usize {
        self.producer.buffer().capacity() - self.producer.slots()
    }

    fn handle(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Load { mode, playlist_id, transition_index, plan, cursor, play } => {
                self.flush();
                self.provider.reset(plan.clone());
                let looping = mode == EngineMode::Audition;
                self.renderer = Some(MixRenderer::new(self.rate, plan, cursor, looping));
                self.buf = vec![0.0; self.renderer.as_ref().map(|r| r.chunk_frames() * 2).unwrap_or(0)];
                self.mode = mode;
                self.playlist_id = playlist_id;
                self.transition_index = transition_index;
                self.playing = play;
                self.finished = false;
                self.error = None;
                self.last_position = self.renderer.as_ref().map(|r| r.position());
                self.shared.paused.store(!play, Ordering::Release);
            }
            Command::UpdatePlan(plan) => {
                if let Some(r) = &mut self.renderer {
                    if let Some(p) = &mut self.provider.plan {
                        *p = plan.clone();
                    }
                    r.set_plan(plan);
                }
            }
            Command::Play => {
                if let Some(r) = &mut self.renderer {
                    if self.finished || r.is_finished() {
                        self.flush();
                        if let Some(r) = &mut self.renderer {
                            r.seek(Cursor { segment: 0, local: 0.0 });
                        }
                        self.finished = false;
                    }
                    self.playing = true;
                    self.shared.paused.store(false, Ordering::Release);
                }
            }
            Command::Pause => {
                self.playing = false;
                self.shared.paused.store(true, Ordering::Release);
                // The callback fades out over a few ms; freeze at the point the fade ends.
                std::thread::sleep(Duration::from_millis(12));
                self.paused_at = self.shared.consumed.load(Ordering::Acquire);
            }
            Command::Stop => {
                self.flush();
                self.renderer = None;
                self.mode = EngineMode::Idle;
                self.playing = false;
                self.finished = false;
                self.transition_index = -1;
                self.last_position = None;
                self.shared.paused.store(true, Ordering::Release);
            }
            Command::Seek(cursor) => self.seek_to(Some(cursor), None, None),
            Command::SeekMix(t) => self.seek_to(None, Some(t), None),
            Command::SeekProgress(p) => self.seek_to(None, None, Some(p)),
            Command::Loaded { generation, index, result } => {
                if generation == self.provider.generation {
                    self.provider.pending.remove(&index);
                    match result {
                        Ok(audio) => {
                            self.provider.loaded.insert(index, audio);
                        }
                        Err(e) => {
                            self.provider.failed = Some(e.clone());
                            self.error = Some(e);
                            self.playing = false;
                            self.shared.paused.store(true, Ordering::Release);
                        }
                    }
                }
            }
            Command::Shutdown => return false,
        }
        true
    }

    fn seek_to(&mut self, cursor: Option<Cursor>, mix: Option<f64>, progress: Option<f64>) {
        let Some(r) = &self.renderer else { return };
        let plan = r.plan().clone();
        let target = if let Some(c) = cursor {
            c
        } else if let Some(t) = mix {
            plan.cursor_at(t)
        } else if let Some(p) = progress {
            match plan.transitions.first() {
                Some(t) if self.mode == EngineMode::Audition => Cursor { segment: 0, local: p.clamp(0.0, 0.9999) * t.geo.beats },
                _ => plan.cursor_at(p.clamp(0.0, 1.0) * plan.total_duration()),
            }
        } else {
            return;
        };
        self.flush();
        if let Some(r) = &mut self.renderer {
            r.seek(target);
            self.last_position = Some(r.position());
        }
        self.finished = false;
    }

    fn fill(&mut self) {
        let Some(r) = &mut self.renderer else { return };
        if !self.playing {
            return;
        }
        let chunk = r.chunk_frames() * 2;
        self.buffering = false;
        while self.producer.slots() >= chunk {
            let position = r.position();
            match r.render(&mut self.provider, &mut self.buf) {
                RenderOutcome::Rendered => {
                    if let Ok(mut w) = self.producer.write_chunk(chunk) {
                        let (a, b) = w.as_mut_slices();
                        let split = a.len();
                        a.copy_from_slice(&self.buf[..split]);
                        b.copy_from_slice(&self.buf[split..split + b.len()]);
                        w.commit_all();
                    }
                    let start = self.written;
                    self.written += (chunk / 2) as u64;
                    let end_position = r.position();
                    self.markers.push_back(Marker { start, end: self.written, position, end_position });
                    self.shared.paused.store(false, Ordering::Release);
                }
                RenderOutcome::Buffering => {
                    self.buffering = true;
                    // Nothing queued yet (track still decoding): hold the device silent instead
                    // of letting it count underruns.
                    if self.producer_len() == 0 {
                        self.shared.paused.store(true, Ordering::Release);
                    }
                    break;
                }
                RenderOutcome::Finished => {
                    self.finished = true;
                    break;
                }
            }
        }
    }

    fn publish(&mut self) {
        // What is coming out of the speaker now: consumed by the callback minus device latency.
        // While paused nothing is heard, so the position stays exactly where it stopped.
        let consumed = if self.playing { self.shared.consumed.load(Ordering::Acquire) } else { self.paused_at };
        let audible = consumed.saturating_sub(self.shared.latency_frames.load(Ordering::Relaxed));
        while let Some(m) = self.markers.front() {
            if m.end <= audible {
                self.last_position = Some(m.end_position);
                self.markers.pop_front();
            } else {
                if m.start <= audible {
                    let t = (audible - m.start) as f64 / (m.end - m.start).max(1) as f64;
                    self.last_position = Some(lerp_position(&m.position, &m.end_position, t));
                }
                break;
            }
        }
        if self.finished && self.markers.is_empty() && self.playing {
            // Everything rendered has been heard.
            self.playing = false;
            self.shared.paused.store(true, Ordering::Release);
            if let Some(r) = &self.renderer {
                self.last_position = Some(r.position());
            }
        }
        if self.shared.stream_error.load(Ordering::Relaxed) && self.error.is_none() {
            self.error = Some("audio device error (disconnected?)".into());
        }
        if let Ok(mut s) = self.status.lock() {
            s.mode = self.mode;
            s.playing = self.playing;
            s.buffering = self.buffering && self.playing;
            s.finished = self.finished && !self.playing;
            s.playlist_id = self.playlist_id;
            s.transition_index = self.transition_index;
            s.plan = self.renderer.as_ref().map(|r| r.plan().clone());
            s.position = self.last_position;
            s.error = self.error.clone();
            s.underruns = self.shared.underruns.load(Ordering::Relaxed);
        }
    }

    fn run(mut self) {
        loop {
            let wait = if self.playing { Duration::from_millis(3) } else { Duration::from_millis(30) };
            match self.cmd_rx.recv_timeout(wait) {
                Ok(cmd) => {
                    if !self.handle(cmd) {
                        break;
                    }
                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                        if !self.handle(cmd) {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.fill();
            self.publish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(values: impl IntoIterator<Item = f32>) -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
        let (mut p, c) = rtrb::RingBuffer::<f32>::new(1 << 14);
        for v in values {
            p.push(v).unwrap();
        }
        (p, c)
    }

    fn max_step(x: &[f32]) -> f32 {
        x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn starts_with_a_fade_in_and_converts_formats() {
        let shared = Shared::new();
        shared.paused.store(false, Ordering::Release);
        let mut st = CallbackState::new(48_000);
        let (_p, mut c) = ring(std::iter::repeat_n(0.5f32, 2000 * 2));
        let mut out = vec![0f32; 1000 * 2];
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        assert!(out[0].abs() < 0.01, "first sample must be near silence");
        assert!((out[1998] - 0.5).abs() < 1e-6, "reaches unity after the ramp");
        assert!(max_step(&out.iter().step_by(2).copied().collect::<Vec<_>>()) < 0.01);
        assert_eq!(shared.consumed.load(Ordering::Relaxed), 1000);
        // i16 device with 4 channels: extra channels are silent.
        let mut out16 = vec![7i16; 10 * 4];
        write_output(&mut out16, 4, &mut c, &shared, &mut st);
        assert_eq!(out16[0], <i16 as cpal::FromSample<f32>>::from_sample_(0.5));
        assert_eq!(out16[2], 0);
        assert_eq!(out16[3], 0);
    }

    #[test]
    fn pause_and_resume_ramp_without_steps() {
        let shared = Shared::new();
        shared.paused.store(false, Ordering::Release);
        let mut st = CallbackState::new(48_000);
        let (_p, mut c) = ring(std::iter::repeat_n(0.8f32, 6000 * 2));
        let mut out = vec![0f32; 1000 * 2];
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        let mut trace: Vec<f32> = out.iter().step_by(2).copied().collect();
        shared.paused.store(true, Ordering::Release);
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        trace.extend(out.iter().step_by(2));
        let consumed_after_pause = shared.consumed.load(Ordering::Relaxed);
        // Paused: fully silent and nothing is consumed.
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        assert!(out.iter().all(|&v| v == 0.0));
        assert_eq!(shared.consumed.load(Ordering::Relaxed), consumed_after_pause);
        trace.extend(out.iter().step_by(2));
        shared.paused.store(false, Ordering::Release);
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        trace.extend(out.iter().step_by(2));
        assert!((trace.last().unwrap() - 0.8).abs() < 1e-6);
        assert!(max_step(&trace) < 0.003, "largest step {}", max_step(&trace));
    }

    #[test]
    fn flush_fades_out_queued_audio_then_drops_it() {
        let shared = Shared::new();
        shared.paused.store(false, Ordering::Release);
        let mut st = CallbackState::new(48_000);
        let (mut p, mut c) = ring(std::iter::repeat_n(0.6f32, 3000 * 2));
        let mut out = vec![0f32; 1000 * 2];
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        let mut trace: Vec<f32> = out.iter().step_by(2).copied().collect();
        shared.flush_req.store(1, Ordering::Release);
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        trace.extend(out.iter().step_by(2));
        assert_eq!(shared.flush_ack.load(Ordering::Acquire), 1);
        assert_eq!(c.slots(), 0, "the rest of the old program was dropped");
        assert_eq!(shared.consumed.load(Ordering::Relaxed), 3000);
        // New program fades in.
        for _ in 0..2000 * 2 {
            p.push(-0.6).unwrap();
        }
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        trace.extend(out.iter().step_by(2));
        assert!((trace.last().unwrap() + 0.6).abs() < 1e-6);
        assert!(max_step(&trace) < 0.003, "largest step {}", max_step(&trace));
    }

    #[test]
    fn underrun_recovers_with_a_fade() {
        let shared = Shared::new();
        shared.paused.store(false, Ordering::Release);
        let mut st = CallbackState::new(48_000);
        let (mut p, mut c) = ring(std::iter::repeat_n(0.7f32, 500 * 2));
        let mut out = vec![0f32; 1000 * 2];
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        assert_eq!(shared.underruns.load(Ordering::Relaxed), 1);
        for _ in 0..1000 * 2 {
            p.push(0.7).unwrap();
        }
        write_output(&mut out, 2, &mut c, &shared, &mut st);
        assert!(out[0] < 0.01, "audio after an underrun fades back in");
    }
}

/// Hardware smoke test (needs a real output device): `cargo test --release -- --ignored engine_plays`.
#[cfg(test)]
mod device_tests {
    use super::*;
    use crate::api::TransitionPreset;
    use crate::mix::build_spec;
    use crate::mix::tests::{plan_track, timing};

    #[test]
    #[ignore]
    fn engine_plays_an_audition_on_the_default_device() {
        let dir = tempfile::tempdir().unwrap();
        let mut tracks = Vec::new();
        for (i, f) in [220.0f32, 330.0].iter().enumerate() {
            let p = dir.path().join(format!("{i}.wav"));
            let spec = hound::WavSpec { channels: 2, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
            let mut w = hound::WavWriter::create(&p, spec).unwrap();
            for n in 0..44_100 * 30 {
                let v = (0.05 * (2.0 * std::f32::consts::PI * f * n as f32 / 44_100.0).sin() * 32767.0) as i32;
                w.write_sample(v).unwrap();
                w.write_sample(v).unwrap();
            }
            w.finalize().unwrap();
            let mut t = plan_track(i as i64, timing(120.0, 30.0, "8A"));
            t.path = p.to_string_lossy().into_owned();
            tracks.push(t);
        }
        let t0 = std::time::Instant::now();
        let engine = AudioEngine::start().expect("engine start");
        eprintln!("engine up in {:?}: {} Hz x{} on {}", t0.elapsed(), engine.sample_rate(), engine.channels(), engine.device_name());
        let spec = build_spec(TransitionPreset::Fade, &tracks[0].timing, &tracks[1].timing, 4, 0);
        let plan = Arc::new(MixPlan::audition(tracks[0].clone(), tracks[1].clone(), spec));
        engine.load(EngineMode::Audition, 1, 0, plan, Cursor { segment: 0, local: 0.0 }, true).unwrap();
        let mut progressed = Vec::new();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            let s = engine.status();
            if let Some(p) = s.position {
                progressed.push(p.overlap_progress);
            }
            assert!(s.error.is_none(), "{:?}", s.error);
        }
        engine.stop().unwrap();
        eprintln!("progress samples: {:?}", &progressed[progressed.len().saturating_sub(5)..]);
        let distinct: std::collections::BTreeSet<u64> = progressed.iter().map(|p| (p * 1e6) as u64).collect();
        assert!(distinct.len() > 5, "playhead did not advance");
        eprintln!("underruns: {}", engine.status().underruns);
    }
}
