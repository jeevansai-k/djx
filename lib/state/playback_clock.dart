/// Display-rate playback clock.
///
/// The Rust engine reports the audible position about 60 times a second. Drawing those values
/// directly makes playheads tick and stutter (reports land between frames and carry audio-buffer
/// jitter). This clock runs a local model at real time and nudges it toward each report
/// (a small phase-locked loop), snapping only on real jumps: seeks, loops, pause/resume.
class PlaybackClock {
  PlaybackClock({DateTime Function()? now}) : _nowFn = now;

  final DateTime Function()? _nowFn;
  final Stopwatch _watch = Stopwatch()..start();

  /// Seconds on a monotonic clock.
  double get now {
    final f = _nowFn;
    if (f != null) return f().microsecondsSinceEpoch / 1e6;
    return _watch.elapsedMicroseconds / 1e6;
  }

  /// Fraction of each error corrected per report.
  static const double gain = 0.12;

  /// Extrapolate at most this long without a report (stalls, buffering).
  static const double maxExtrapolation = 0.3;

  bool _running = false;
  Object? _program;

  // Mix time (seconds).
  double _mixBase = 0;
  double _mixAt = 0;

  // Overlap progress, unwrapped across audition loops (laps + fraction).
  double _ovBase = 0;
  double _ovAt = 0;
  double _lastOv = 0;
  int _lap = 0;

  /// Overlap progress per second while auditioning (1 / overlap duration).
  double overlapRate = 0;

  bool get running => _running;

  double _dt(double at) => (now - at).clamp(0.0, maxExtrapolation);

  double get mixSeconds => _running ? _mixBase + _dt(_mixAt) : _mixBase;

  /// Overlap progress 0..1.
  double get overlapProgress {
    final c = _running ? _ovBase + _dt(_ovAt) * overlapRate : _ovBase;
    return c - c.floorToDouble();
  }

  /// Feed a report. [program] identifies what is playing (mode/playlist/transition); a change
  /// resets the model.
  void report({
    required Object program,
    required bool playing,
    required double mixSeconds,
    required double overlapProgress,
  }) {
    final t = now;
    final fresh = program != _program;
    _program = program;

    // Mix time.
    final predicted = this.mixSeconds;
    final err = mixSeconds - predicted;
    if (fresh || !playing || !_running || err.abs() > 0.25) {
      _mixBase = mixSeconds;
    } else {
      _mixBase = predicted + err * gain;
    }
    _mixAt = t;

    // Overlap progress, unwrapping loop wrap-arounds.
    if (fresh) {
      _lap = 0;
    } else if (overlapProgress < _lastOv - 0.5) {
      _lap++;
    } else if (overlapProgress > _lastOv + 0.5) {
      _lap = (_lap - 1).clamp(0, 1 << 30);
    }
    _lastOv = overlapProgress;
    final reported = _lap + overlapProgress;
    final ovPredicted = _running ? _ovBase + _dt(_ovAt) * overlapRate : _ovBase;
    final ovErr = reported - ovPredicted;
    if (fresh || !playing || !_running || ovErr.abs() > 0.08) {
      _ovBase = reported;
    } else {
      _ovBase = ovPredicted + ovErr * gain;
    }
    _ovAt = t;
    _running = playing;
  }

  /// Immediately freeze or resume (optimistic UI before the engine confirms).
  void setRunning(bool running) {
    if (running == _running) return;
    _mixBase = mixSeconds;
    final c = _running ? _ovBase + _dt(_ovAt) * overlapRate : _ovBase;
    _ovBase = c;
    _mixAt = now;
    _ovAt = now;
    _running = running;
  }

  /// Jump the model (user seek) so the playhead moves instantly.
  void jump({double? mixSeconds, double? overlapProgress}) {
    final t = now;
    if (mixSeconds != null) {
      _mixBase = mixSeconds;
      _mixAt = t;
    }
    if (overlapProgress != null) {
      _ovBase = _lap + overlapProgress;
      _lastOv = overlapProgress;
      _ovAt = t;
    }
  }
}
