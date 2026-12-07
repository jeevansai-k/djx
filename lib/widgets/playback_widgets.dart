import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart' as djx;
import '../state/playback_clock.dart';
import '../theme/djx_theme.dart';

/// Rebuilds only when [select] of the playback state changes (playback reports arrive ~60x/s;
/// most widgets only care about a few fields). Use records for multi-field selections.
class PlaybackSelect<T> extends StatefulWidget {
  const PlaybackSelect({super.key, required this.listenable, required this.select, required this.builder});

  final ValueListenable<djx.PlaybackState?> listenable;
  final T Function(djx.PlaybackState? state) select;
  final Widget Function(BuildContext context, T value) builder;

  @override
  State<PlaybackSelect<T>> createState() => _PlaybackSelectState<T>();
}

class _PlaybackSelectState<T> extends State<PlaybackSelect<T>> {
  late T _value;

  @override
  void initState() {
    super.initState();
    _value = widget.select(widget.listenable.value);
    widget.listenable.addListener(_changed);
  }

  @override
  void didUpdateWidget(covariant PlaybackSelect<T> old) {
    super.didUpdateWidget(old);
    if (old.listenable != widget.listenable) {
      old.listenable.removeListener(_changed);
      widget.listenable.addListener(_changed);
    }
    _value = widget.select(widget.listenable.value);
  }

  @override
  void dispose() {
    widget.listenable.removeListener(_changed);
    super.dispose();
  }

  void _changed() {
    final v = widget.select(widget.listenable.value);
    if (v != _value) setState(() => _value = v);
  }

  @override
  Widget build(BuildContext context) => widget.builder(context, _value);
}

/// A seekable mix progress bar that glides at display rate from the [PlaybackClock], with a
/// draggable thumb (seek happens on release, so dragging never stutters the audio).
class SmoothMixProgress extends StatefulWidget {
  const SmoothMixProgress({
    super.key,
    required this.clock,
    required this.playback,
    required this.duration,
    required this.onSeek,
  });

  final PlaybackClock clock;
  final ValueListenable<djx.PlaybackState?> playback;
  final double duration;
  final ValueChanged<double> onSeek;

  @override
  State<SmoothMixProgress> createState() => _SmoothMixProgressState();
}

class _SmoothMixProgressState extends State<SmoothMixProgress> with SingleTickerProviderStateMixin {
  late final Ticker _ticker = createTicker((_) => _sample());
  final ValueNotifier<double> _position = ValueNotifier(0);
  double? _drag;
  bool _hover = false;

  @override
  void initState() {
    super.initState();
    widget.playback.addListener(_playbackChanged);
    _playbackChanged();
  }

  @override
  void didUpdateWidget(covariant SmoothMixProgress old) {
    super.didUpdateWidget(old);
    if (old.playback != widget.playback) {
      old.playback.removeListener(_playbackChanged);
      widget.playback.addListener(_playbackChanged);
    }
  }

  @override
  void dispose() {
    widget.playback.removeListener(_playbackChanged);
    _ticker.dispose();
    _position.dispose();
    super.dispose();
  }

  void _playbackChanged() {
    final playing = widget.playback.value?.playing ?? false;
    if (playing && !_ticker.isActive) {
      _ticker.start();
    } else if (!playing && _ticker.isActive) {
      _ticker.stop();
    }
    _sample();
  }

  void _sample() {
    final v = _drag ?? widget.clock.mixSeconds;
    if ((v - _position.value).abs() > 1e-4) _position.value = v;
  }

  double _secondsAt(double dx, double width) => (dx / width).clamp(0.0, 1.0) * widget.duration;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: [
        _TimeLabel(position: _position),
        const SizedBox(width: 10),
        Expanded(
          child: LayoutBuilder(
            builder: (context, c) {
              final w = c.maxWidth;
              return MouseRegion(
                cursor: SystemMouseCursors.click,
                onEnter: (_) => setState(() => _hover = true),
                onExit: (_) => setState(() => _hover = false),
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTapUp: (d) {
                    final s = _secondsAt(d.localPosition.dx, w);
                    _position.value = s;
                    widget.onSeek(s);
                  },
                  onHorizontalDragStart: (d) {
                    _drag = _secondsAt(d.localPosition.dx, w);
                    _sample();
                    setState(() {});
                  },
                  onHorizontalDragUpdate: (d) {
                    _drag = _secondsAt(d.localPosition.dx, w);
                    _sample();
                  },
                  onHorizontalDragEnd: (_) {
                    final s = _drag;
                    _drag = null;
                    if (s != null) widget.onSeek(s);
                    setState(() {});
                  },
                  child: SizedBox(
                    height: 18,
                    child: CustomPaint(
                      painter: _ProgressPainter(
                        position: _position,
                        duration: widget.duration,
                        emphasised: _hover || _drag != null,
                      ),
                    ),
                  ),
                ),
              );
            },
          ),
        ),
        const SizedBox(width: 10),
        SizedBox(width: 44, child: Text(formatClock(widget.duration), style: DjxText.meta)),
      ],
    );
  }
}

class _TimeLabel extends StatelessWidget {
  const _TimeLabel({required this.position});
  final ValueListenable<double> position;

  @override
  Widget build(BuildContext context) {
    // Only rebuilds when the displayed second changes.
    return SizedBox(
      width: 44,
      child: ValueListenableBuilder<double>(
        valueListenable: position,
        builder: (context, v, _) => _Seconds(seconds: v.floor()),
      ),
    );
  }
}

class _Seconds extends StatelessWidget {
  const _Seconds({required this.seconds});
  final int seconds;

  @override
  Widget build(BuildContext context) =>
      Text(formatClock(seconds.toDouble()), textAlign: TextAlign.right, style: DjxText.meta);
}

class _ProgressPainter extends CustomPainter {
  _ProgressPainter({required this.position, required this.duration, required this.emphasised})
    : super(repaint: position);

  final ValueListenable<double> position;
  final double duration;
  final bool emphasised;

  @override
  void paint(Canvas canvas, Size size) {
    final cy = size.height / 2;
    final h = emphasised ? 5.0 : 3.0;
    final track = RRect.fromRectAndRadius(Rect.fromLTWH(0, cy - h / 2, size.width, h), Radius.circular(h));
    canvas.drawRRect(track, Paint()..color = const Color(0x2EFFFFFF));
    final f = duration <= 0 ? 0.0 : (position.value / duration).clamp(0.0, 1.0);
    final x = f * size.width;
    canvas.drawRRect(
      RRect.fromRectAndRadius(Rect.fromLTWH(0, cy - h / 2, x, h), Radius.circular(h)),
      Paint()..color = emphasised ? DjxColors.accent : DjxColors.textPrimary,
    );
    if (emphasised) canvas.drawCircle(Offset(x, cy), 6, Paint()..color = DjxColors.textPrimary);
  }

  @override
  bool shouldRepaint(covariant _ProgressPainter old) => old.duration != duration || old.emphasised != emphasised;
}

/// Cross-fading play/pause glyph.
class PlayPauseGlyph extends StatelessWidget {
  const PlayPauseGlyph({
    super.key,
    required this.playing,
    required this.size,
    required this.color,
    this.filledCircle = false,
  });

  final bool playing;
  final double size;
  final Color color;
  final bool filledCircle;

  @override
  Widget build(BuildContext context) {
    final icon = filledCircle
        ? (playing ? Icons.pause_circle_filled_rounded : Icons.play_circle_fill_rounded)
        : (playing ? Icons.pause_rounded : Icons.play_arrow_rounded);
    return AnimatedSwitcher(
      duration: const Duration(milliseconds: 160),
      switchInCurve: Curves.easeOutCubic,
      switchOutCurve: Curves.easeInCubic,
      transitionBuilder: (child, anim) => FadeTransition(
        opacity: anim,
        child: ScaleTransition(scale: Tween(begin: 0.75, end: 1.0).animate(anim), child: child),
      ),
      child: Icon(icon, key: ValueKey(playing), size: size, color: color),
    );
  }
}
