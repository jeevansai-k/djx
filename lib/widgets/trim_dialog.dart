import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart' as djx;
import '../state/djx_controller.dart';
import '../theme/djx_theme.dart';
import 'cover_art.dart';

enum _Grab { start, end, both }

/// Pick the part of a song a playlist entry plays. Handles snap to bars (downbeats) by default;
/// dragging inside the selection moves it as a whole. Preview plays exactly the selection.
class TrimDialog extends StatefulWidget {
  const TrimDialog({super.key, required this.controller, required this.track, required this.trim});

  final DjxController controller;
  final djx.TrackInfo track;
  final djx.TrimRange trim;

  static Future<void> show(BuildContext context, DjxController controller, djx.TrackInfo track, djx.TrimRange trim) {
    return showDialog<void>(
      context: context,
      builder: (_) => TrimDialog(controller: controller, track: track, trim: trim),
    );
  }

  @override
  State<TrimDialog> createState() => _TrimDialogState();
}

class _TrimDialogState extends State<TrimDialog> with SingleTickerProviderStateMixin {
  static const double minLength = 4.0;

  late double _start = widget.trim.trimmed ? widget.trim.startSecs : 0;
  late double _end = widget.trim.trimmed ? widget.trim.endSecs : widget.track.durationSecs;
  djx.WaveformData? _wave;
  bool _snap = true;
  _Grab? _grab;
  double _grabOffset = 0;
  final ValueNotifier<double?> _playhead = ValueNotifier(null);
  late final Ticker _ticker = createTicker((_) => _tick());

  double get _duration => widget.track.durationSecs;

  @override
  void initState() {
    super.initState();
    widget.controller.waveform(widget.track.id).then((w) {
      if (mounted) setState(() => _wave = w);
    }, onError: (Object _) {});
    _ticker.start();
  }

  @override
  void dispose() {
    if (_previewing) widget.controller.stopPlayback();
    _ticker.dispose();
    _playhead.dispose();
    super.dispose();
  }

  bool get _previewing {
    final s = widget.controller.playback.value;
    return s != null && s.mode == djx.PlaybackMode.playlist && s.playlistId == -1 && s.playing;
  }

  void _tick() {
    final s = widget.controller.playback.value;
    final active = s != null && s.mode == djx.PlaybackMode.playlist && s.playlistId == -1 && !s.finished;
    final v = active ? _start + widget.controller.clock.mixSeconds : null;
    if (v != _playhead.value) _playhead.value = v;
  }

  double _snapTime(double t) {
    final w = _wave;
    if (!_snap || w == null || w.downbeats.isEmpty) return (t * 10).roundToDouble() / 10;
    var best = w.downbeats.first;
    for (final d in w.downbeats) {
      if ((d - t).abs() < (best - t).abs()) best = d;
    }
    // Also allow the very start and end of the song.
    if (t.abs() < (best - t).abs()) best = 0;
    if ((_duration - t).abs() < (best - t).abs()) best = _duration;
    return best;
  }

  double _timeAt(double dx, double width) => (dx / width).clamp(0.0, 1.0) * _duration;

  void _onPanStart(DragStartDetails d, double width) {
    final t = _timeAt(d.localPosition.dx, width);
    final px = (_duration / width).abs();
    final ds = (t - _start).abs() / px;
    final de = (t - _end).abs() / px;
    if (math.min(ds, de) <= 18) {
      _grab = ds <= de ? _Grab.start : _Grab.end;
    } else if (t > _start && t < _end) {
      _grab = _Grab.both;
      _grabOffset = t - _start;
    } else {
      _grab = t < _start ? _Grab.start : _Grab.end;
    }
    _onPanUpdate(d.localPosition.dx, width);
  }

  void _onPanUpdate(double dx, double width) {
    final t = _timeAt(dx, width);
    setState(() {
      switch (_grab) {
        case _Grab.start:
          _start = _snapTime(t).clamp(0.0, _end - minLength);
        case _Grab.end:
          _end = _snapTime(t).clamp(_start + minLength, _duration);
        case _Grab.both:
          final len = _end - _start;
          final s = _snapTime((t - _grabOffset).clamp(0.0, _duration - len));
          _start = s.clamp(0.0, _duration - len);
          _end = _start + len;
        case null:
          break;
      }
    });
  }

  Future<void> _togglePreview() async {
    if (_previewing) {
      widget.controller.stopPlayback();
    } else {
      await widget.controller.previewRange(widget.track.id, _start, _end);
    }
    setState(() {});
  }

  Future<void> _save() async {
    final ok = await widget.controller.setTrim(widget.track.id, _start, _end);
    if (ok && mounted) Navigator.of(context).pop();
  }

  Future<void> _reset() async {
    await widget.controller.clearTrim(widget.track.id);
    if (mounted) Navigator.of(context).pop();
  }

  String _fmt(double s) {
    final ms = ((s - s.floorToDouble()) * 10).floor();
    return '${formatClock(s)}.$ms';
  }

  @override
  Widget build(BuildContext context) {
    final t = widget.track;
    return AlertDialog(
      titlePadding: const EdgeInsets.fromLTRB(20, 18, 20, 0),
      title: Row(
        children: [
          CoverArt(path: t.coverPath, size: 44, seed: t.title),
          const SizedBox(width: 12),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('Trim "${t.title}"', maxLines: 1, overflow: TextOverflow.ellipsis, style: DjxText.title),
                Text('Only this part plays in the playlist', style: DjxText.meta),
              ],
            ),
          ),
        ],
      ),
      content: SizedBox(
        width: 620,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const SizedBox(height: 8),
            Container(
              height: 130,
              decoration: BoxDecoration(
                color: const Color(0x66000000),
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: DjxColors.glassEdge),
              ),
              clipBehavior: Clip.antiAlias,
              child: LayoutBuilder(
                builder: (context, c) {
                  final w = c.maxWidth;
                  return MouseRegion(
                    cursor: SystemMouseCursors.resizeLeftRight,
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      dragStartBehavior: DragStartBehavior.down,
                      onHorizontalDragStart: (d) => _onPanStart(d, w),
                      onHorizontalDragUpdate: (d) => _onPanUpdate(d.localPosition.dx, w),
                      onHorizontalDragEnd: (_) => _grab = null,
                      child: CustomPaint(
                        size: Size(w, 130),
                        painter: TrimOverviewPainter(
                          wave: _wave,
                          duration: _duration,
                          start: _start,
                          end: _end,
                          playhead: _playhead,
                        ),
                      ),
                    ),
                  );
                },
              ),
            ),
            const SizedBox(height: 12),
            Wrap(
              spacing: 18,
              runSpacing: 6,
              children: [
                Text('Start ${_fmt(_start)}', style: DjxText.meta.copyWith(color: DjxColors.textPrimary)),
                Text('End ${_fmt(_end)}', style: DjxText.meta.copyWith(color: DjxColors.textPrimary)),
                Text('Length ${_fmt(_end - _start)} of ${formatClock(_duration)}', style: DjxText.meta),
              ],
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                Switch(value: _snap, onChanged: (v) => setState(() => _snap = v)),
                const SizedBox(width: 6),
                Text(_snap ? 'Snap to bars' : 'Free (0.1 s)', style: DjxText.subtitle),
                const Spacer(),
                ValueListenableBuilder<djx.PlaybackState?>(
                  valueListenable: widget.controller.playback,
                  builder: (context, _, _) => TextButton.icon(
                    onPressed: _togglePreview,
                    icon: Icon(_previewing ? Icons.stop_rounded : Icons.play_arrow_rounded),
                    label: Text(_previewing ? 'Stop' : 'Preview'),
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
      actions: [
        if (widget.trim.trimmed) TextButton(onPressed: _reset, child: const Text('Use whole song')),
        TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Cancel')),
        FilledButton(onPressed: _save, child: const Text('Save trim')),
      ],
    );
  }
}

/// Whole-song 3-band waveform with the kept part highlighted and drag handles at its edges.
class TrimOverviewPainter extends CustomPainter {
  TrimOverviewPainter({
    required this.wave,
    required this.duration,
    required this.start,
    required this.end,
    required this.playhead,
  }) : super(repaint: playhead);

  final djx.WaveformData? wave;
  final double duration;
  final double start;
  final double end;
  final ValueListenable<double?> playhead;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final mid = size.height / 2;
    final half = size.height / 2 - 10;
    double x(double t) => duration <= 0 ? 0 : t / duration * w;
    final data = wave;
    if (data != null && data.low.isNotEmpty) {
      const step = 2.0;
      final cols = (w / step).floor();
      final n = data.low.length;
      final pps = data.peaksPerSecond;
      final lists = [<double>[], <double>[], <double>[]];
      final bands = [data.low, data.mid, data.high];
      for (var c = 0; c < cols; c++) {
        final t0 = c * step / w * duration;
        final t1 = (c + 1) * step / w * duration;
        final i0 = (t0 * pps).floor().clamp(0, n);
        final i1 = math.max(i0 + 1, (t1 * pps).ceil()).clamp(0, n);
        final px = c * step + 0.75;
        for (var b = 0; b < 3; b++) {
          var peak = 0;
          for (var i = i0; i < i1; i++) {
            if (bands[b][i] > peak) peak = bands[b][i];
          }
          if (peak == 0) continue;
          final h = math.max(0.6, peak / 255 * half);
          lists[b].addAll([px, mid - h, px, mid + h]);
        }
      }
      const colours = [DjxColors.low, DjxColors.mid, DjxColors.high];
      for (var b = 0; b < 3; b++) {
        if (lists[b].isEmpty) continue;
        canvas.drawRawPoints(
          ui.PointMode.lines,
          Float32List.fromList(lists[b]),
          Paint()
            ..color = colours[b]
            ..strokeWidth = 1.5,
        );
      }
      // Bar lines along the bottom.
      final tick = Paint()
        ..color = DjxColors.gridBar
        ..strokeWidth = 1;
      final every = math.max(1, (data.downbeats.length / (w / 8)).ceil());
      for (var i = 0; i < data.downbeats.length; i += every) {
        final px = x(data.downbeats[i]);
        canvas.drawLine(Offset(px, size.height - 6), Offset(px, size.height), tick);
      }
    } else {
      canvas.drawLine(Offset(0, mid), Offset(w, mid), Paint()..color = DjxColors.divider);
    }

    // Dim what is cut away.
    final shade = Paint()..color = const Color(0xB30A0B0D);
    canvas.drawRect(Rect.fromLTRB(0, 0, x(start), size.height), shade);
    canvas.drawRect(Rect.fromLTRB(x(end), 0, w, size.height), shade);

    // Handles.
    final edge = Paint()
      ..color = DjxColors.accent
      ..strokeWidth = 2;
    for (final t in [start, end]) {
      final px = x(t).clamp(1.0, w - 1);
      canvas.drawLine(Offset(px, 0), Offset(px, size.height), edge);
      final grip = RRect.fromRectAndRadius(
        Rect.fromCenter(center: Offset(px, mid), width: 10, height: 34),
        const Radius.circular(5),
      );
      canvas.drawRRect(grip, Paint()..color = DjxColors.accent);
      for (final dy in [-6.0, 0.0, 6.0]) {
        canvas.drawLine(
          Offset(px - 2.5, mid + dy),
          Offset(px + 2.5, mid + dy),
          Paint()
            ..color = DjxColors.background
            ..strokeWidth = 1.5,
        );
      }
    }

    final p = playhead.value;
    if (p != null) {
      final px = x(p);
      canvas.drawLine(
        Offset(px, 0),
        Offset(px, size.height),
        Paint()
          ..color = DjxColors.textPrimary
          ..strokeWidth = 1.5,
      );
    }
  }

  @override
  bool shouldRepaint(covariant TrimOverviewPainter old) =>
      old.wave != wave || old.start != start || old.end != end || old.duration != duration;
}
