import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:material_ui/material_ui.dart';

/// Lenis-style smooth wheel scrolling for Flutter.
///
/// Mouse-wheel notches normally jump the list by a fixed step. This controller keeps a scroll
/// *target* that wheel events move, and every frame eases the real position toward it with
/// Lenis' exponential `lerp` (made frame-rate independent). Drags, flings, scrollbars and
/// programmatic `animateTo` behave exactly as before; touch platforms are left untouched.
class LenisScrollController extends ScrollController {
  LenisScrollController({this.lerp = 0.1, this.wheelMultiplier = 1.0, super.debugLabel});

  /// Fraction of the remaining distance covered per 60 Hz frame (Lenis default 0.1).
  final double lerp;
  final double wheelMultiplier;

  static bool get supported => switch (defaultTargetPlatform) {
    TargetPlatform.linux || TargetPlatform.windows || TargetPlatform.macOS => true,
    _ => false,
  };

  @override
  ScrollPosition createScrollPosition(ScrollPhysics physics, ScrollContext context, ScrollPosition? oldPosition) {
    if (!supported) return super.createScrollPosition(physics, context, oldPosition);
    return LenisScrollPosition(
      physics: physics,
      context: context,
      initialPixels: initialScrollOffset,
      keepScrollOffset: keepScrollOffset,
      oldPosition: oldPosition,
      debugLabel: debugLabel,
      lerp: lerp,
      wheelMultiplier: wheelMultiplier,
    );
  }
}

class LenisScrollPosition extends ScrollPositionWithSingleContext {
  LenisScrollPosition({
    required super.physics,
    required super.context,
    super.initialPixels,
    super.keepScrollOffset,
    super.oldPosition,
    super.debugLabel,
    required this.lerp,
    required this.wheelMultiplier,
  });

  final double lerp;
  final double wheelMultiplier;

  double? _target;
  Ticker? _ticker;
  Duration _last = Duration.zero;
  bool _driving = false;

  /// Where the wheel wants the list to end up (`null` when idle).
  double? get target => _target;

  @override
  void pointerScroll(double delta) {
    if (delta == 0.0) return;
    final base = _target ?? pixels;
    final next = (base + delta * wheelMultiplier).clamp(minScrollExtent, maxScrollExtent);
    if (_target == null && next == pixels) return;
    _target = next;
    _ticker ??= context.vsync.createTicker(_tick);
    if (!_ticker!.isActive) {
      _last = Duration.zero;
      _ticker!.start();
    }
  }

  void _tick(Duration elapsed) {
    final target = _target;
    if (target == null) {
      _ticker?.stop();
      return;
    }
    final dt = _last == Duration.zero ? 1 / 60 : ((elapsed - _last).inMicroseconds / 1e6).clamp(0.0, 0.05);
    _last = elapsed;
    final goal = target.clamp(minScrollExtent, maxScrollExtent);
    final k = 1 - math.pow(1 - lerp, dt * 60);
    var next = pixels + (goal - pixels) * k;
    if ((goal - next).abs() < 0.5) {
      next = goal;
      _target = null;
    }
    _driving = true;
    try {
      super.pointerScroll(next - pixels);
    } finally {
      _driving = false;
    }
    if (_target == null) _ticker?.stop();
  }

  @override
  void beginActivity(ScrollActivity? newActivity) {
    // A drag, fling or animateTo from anyone else takes over from the wheel easing.
    if (!_driving && newActivity is! IdleScrollActivity && _target != null) {
      _target = null;
      _ticker?.stop();
    }
    super.beginActivity(newActivity);
  }

  @override
  void dispose() {
    _ticker?.dispose();
    _ticker = null;
    super.dispose();
  }
}
