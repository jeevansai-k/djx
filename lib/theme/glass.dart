import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import 'djx_theme.dart';

/// Material weights, after Apple's materials: heavier glass is darker and blurrier and separates
/// structural regions (sidebar, bars, the editor stage); lighter glass is more see-through and
/// marks small interactive controls. Bigger surfaces use heavier weights and deeper shadows.
enum GlassWeight {
  /// Chips and pills floating over content.
  ultraThin(blur: 14, top: Color(0x24FFFFFF), bottom: Color(0x0FFFFFFF), edge: 0x33, shadow: 0),

  /// Small floating panels (HUDs, toasts).
  thin(blur: 20, top: Color(0x8C1A1D25), bottom: Color(0x99121419), edge: 0x2E, shadow: 18),

  /// Floating bars (now playing, selection bar).
  regular(blur: 30, top: Color(0xB3181B22), bottom: Color(0xC70F1116), edge: 0x29, shadow: 32),

  /// Structural regions (sidebar, drawer, editor stage).
  thick(blur: 40, top: Color(0xC7111318), bottom: Color(0xD90B0C10), edge: 0x1F, shadow: 40),

  /// Edge-to-edge chrome (top bar): no radius or shadow, content scrolls underneath.
  chrome(blur: 32, top: Color(0xA60A0B0E), bottom: Color(0xB80A0B0E), edge: 0x14, shadow: 0);

  const GlassWeight({
    required this.blur,
    required this.top,
    required this.bottom,
    required this.edge,
    required this.shadow,
  });

  /// Backdrop blur sigma.
  final double blur;

  /// Fill gradient, lighter at the top like light falling on the material.
  final Color top;
  final Color bottom;

  /// Alpha of the bright 1 px top edge (light catching the material).
  final int edge;

  /// Drop-shadow blur radius; 0 for none.
  final double shadow;

  /// Solid fill used when the platform asks for higher contrast (reduced transparency).
  Color get solid => Color.alphaBlend(bottom.withValues(alpha: 1), DjxColors.background);
}

/// Whether to draw glass as frosted-solid instead (high-contrast accessibility setting, or tests
/// that cannot rasterize backdrop filters).
bool glassReduced(BuildContext context) => MediaQuery.maybeHighContrastOf(context) ?? false;

/// A translucent material: backdrop blur + saturation, a top-lit fill, a bright hairline edge and
/// (for larger weights) a soft shadow. Content behind it stays visible but out of focus.
class Glass extends StatelessWidget {
  const Glass({
    super.key,
    required this.child,
    this.weight = GlassWeight.regular,
    this.borderRadius = const BorderRadius.all(Radius.circular(20)),
    this.padding,
    this.tint,
    this.edgeColor,
  });

  final Widget child;
  final GlassWeight weight;
  final BorderRadius borderRadius;
  final EdgeInsetsGeometry? padding;

  /// Optional colour washed over the fill (selected / accent glass).
  final Color? tint;

  /// Overrides the hairline colour (e.g. an accent outline when selected).
  final Color? edgeColor;

  @override
  Widget build(BuildContext context) {
    final reduced = glassReduced(context);
    var top = reduced ? weight.solid : weight.top;
    var bottom = reduced ? weight.solid : weight.bottom;
    final t = tint;
    if (t != null) {
      top = Color.alphaBlend(t, top);
      bottom = Color.alphaBlend(t, bottom);
    }
    Widget content = DecoratedBox(
      decoration: BoxDecoration(
        borderRadius: borderRadius,
        gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [top, bottom]),
      ),
      position: DecorationPosition.background,
      child: Material(
        type: MaterialType.transparency,
        borderRadius: borderRadius,
        clipBehavior: Clip.antiAlias,
        child: padding == null ? child : Padding(padding: padding!, child: child),
      ),
    );
    content = CustomPaint(
      foregroundPainter: _GlassEdgePainter(
        radius: borderRadius,
        color: edgeColor ?? Color.fromARGB(reduced ? 0x40 : weight.edge, 255, 255, 255),
        topLit: edgeColor == null,
        chrome: weight == GlassWeight.chrome,
      ),
      child: content,
    );
    if (!reduced && weight.blur > 0) {
      final filter = ui.ImageFilter.compose(
        outer: const ui.ColorFilter.matrix(_saturate),
        inner: ui.ImageFilter.blur(sigmaX: weight.blur, sigmaY: weight.blur, tileMode: TileMode.mirror),
      );
      content = ClipRRect(
        borderRadius: borderRadius,
        child: BackdropGroup.of(context) != null
            ? BackdropFilter.grouped(filter: filter, child: content)
            : BackdropFilter(filter: filter, child: content),
      );
    }
    if (weight.shadow > 0) {
      content = DecoratedBox(
        decoration: BoxDecoration(
          borderRadius: borderRadius,
          boxShadow: [
            BoxShadow(
              color: const Color(0x66000000),
              blurRadius: weight.shadow,
              spreadRadius: -weight.shadow / 4,
              offset: Offset(0, weight.shadow / 3),
            ),
          ],
        ),
        child: content,
      );
    }
    return content;
  }
}

/// Saturation 1.5 (Rec. 709 luma weights): blurred glows read as coloured light, not grey mud.
const List<double> _saturate = <double>[
  1.3937, -0.3576, -0.0361, 0, 0, //
  -0.1063, 1.1424, -0.0361, 0, 0, //
  -0.1063, -0.3576, 1.4639, 0, 0, //
  0, 0, 0, 1, 0,
];

class _GlassEdgePainter extends CustomPainter {
  _GlassEdgePainter({required this.radius, required this.color, required this.topLit, required this.chrome});
  final BorderRadius radius;
  final Color color;
  final bool topLit;
  final bool chrome;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    final paint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1;
    if (chrome) {
      // Edge-to-edge chrome: only a faint hairline where the bar meets the content below.
      paint.shader = LinearGradient(
        colors: [color.withValues(alpha: 0), color, color.withValues(alpha: 0)],
        stops: const [0, 0.5, 1],
      ).createShader(rect);
      canvas.drawLine(Offset(0, size.height - 0.5), Offset(size.width, size.height - 0.5), paint);
      return;
    }
    paint.shader = topLit
        ? LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [
              color,
              color.withValues(alpha: color.a * 0.25),
            ],
          ).createShader(rect)
        : null;
    if (!topLit) paint.color = color;
    canvas.drawRRect(radius.toRRect(rect).deflate(0.5), paint);
  }

  @override
  bool shouldRepaint(covariant _GlassEdgePainter old) =>
      old.radius != radius || old.color != color || old.topLit != topLit || old.chrome != chrome;
}

/// Capsule of glass for small controls (play pill, bars pill, HUDs).
class GlassPill extends StatelessWidget {
  const GlassPill({
    super.key,
    required this.child,
    this.padding = const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
    this.weight = GlassWeight.thin,
    this.tint,
    this.edgeColor,
  });

  final Widget child;
  final EdgeInsetsGeometry padding;
  final GlassWeight weight;
  final Color? tint;
  final Color? edgeColor;

  @override
  Widget build(BuildContext context) {
    return Glass(
      weight: weight,
      borderRadius: const BorderRadius.all(Radius.circular(999)),
      tint: tint,
      edgeColor: edgeColor,
      padding: padding,
      child: child,
    );
  }
}

/// Feedback on pointer-down: the child dips to 97 % at once and springs back on release, so a
/// press is felt before the tap is recognized.
class Pressable extends StatefulWidget {
  const Pressable({super.key, required this.child, this.enabled = true, this.scale = 0.97});
  final Widget child;
  final bool enabled;
  final double scale;

  @override
  State<Pressable> createState() => _PressableState();
}

class _PressableState extends State<Pressable> {
  bool _down = false;

  void _set(bool down) {
    if (_down != down && mounted) setState(() => _down = down);
  }

  @override
  Widget build(BuildContext context) {
    final reduce = MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    return Listener(
      onPointerDown: widget.enabled ? (_) => _set(true) : null,
      onPointerUp: (_) => _set(false),
      onPointerCancel: (_) => _set(false),
      child: AnimatedScale(
        scale: _down && !reduce ? widget.scale : 1,
        duration: Duration(milliseconds: _down ? 90 : 220),
        curve: _down ? Curves.easeOut : Curves.easeOutCubic,
        child: widget.child,
      ),
    );
  }
}

/// The surface everything floats on: near-black with a few large, soft glows that give the glass
/// something to blur. The main glow takes [tint] (the playing track's artwork colour) and eases
/// to a new colour when the track changes; nothing loops or drifts on its own.
class AmbientBackground extends StatelessWidget {
  const AmbientBackground({super.key, required this.child, this.tint});

  final Widget child;
  final Color? tint;

  @override
  Widget build(BuildContext context) {
    final reduced = glassReduced(context);
    return Stack(
      fit: StackFit.passthrough,
      children: [
        Positioned.fill(
          child: RepaintBoundary(
            child: TweenAnimationBuilder<Color?>(
              tween: ColorTween(end: tint ?? DjxColors.accent),
              duration: const Duration(milliseconds: 1400),
              curve: Curves.easeInOut,
              builder: (context, c, _) => CustomPaint(painter: _AmbientPainter(c ?? DjxColors.accent, reduced)),
            ),
          ),
        ),
        child,
      ],
    );
  }
}

class _AmbientPainter extends CustomPainter {
  _AmbientPainter(this.tint, this.reduced);
  final Color tint;
  final bool reduced;

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    canvas.drawRect(rect, Paint()..color = const Color(0xFF07080A));
    if (reduced || size.isEmpty) return;
    final r = size.longestSide;
    void glow(Offset c, double radius, Color color, double alpha) {
      canvas.drawRect(
        rect,
        Paint()
          ..shader = RadialGradient(
            colors: [
              color.withValues(alpha: alpha),
              color.withValues(alpha: alpha * 0.35),
              color.withValues(alpha: 0),
            ],
            stops: const [0, 0.45, 1],
          ).createShader(Rect.fromCircle(center: c, radius: radius)),
      );
    }

    glow(Offset(size.width * 0.12, -size.height * 0.05), r * 0.75, tint, 0.30);
    glow(Offset(size.width * 1.02, size.height * 0.32), r * 0.6, DjxColors.low, 0.22);
    glow(Offset(size.width * 0.55, size.height * 1.08), r * 0.55, DjxColors.fx, 0.12);
    // Gentle vignette keeps the edges quiet behind the chrome.
    canvas.drawRect(
      rect,
      Paint()
        ..shader = RadialGradient(
          radius: 1.1,
          colors: const [Color(0x00000000), Color(0x73000000)],
          stops: const [0.55, 1],
        ).createShader(rect),
    );
  }

  @override
  bool shouldRepaint(covariant _AmbientPainter old) => old.tint != tint || old.reduced != reduced;
}

/// Picks a glow colour from artwork: the average of a tiny decode, pushed to a vivid but dark
/// enough tone. Falls back to a stable colour derived from [seed].
abstract final class ArtworkTint {
  static final Map<String, Color> _cache = {};
  static final Map<String, Future<Color?>> _pending = {};

  static const List<Color> _seedPalette = [
    Color(0xFF3B82F6),
    Color(0xFFF97316),
    Color(0xFF22C55E),
    Color(0xFFA855F7),
    Color(0xFF14B8A6),
    Color(0xFFEC4899),
  ];

  static Color fromSeed(String seed) => _seedPalette[seed.hashCode.abs() % _seedPalette.length];

  static Color? cached(String? path) => path == null ? null : _cache[path];

  static Future<Color?> of(String? path) {
    if (path == null) return Future.value(null);
    final hit = _cache[path];
    if (hit != null) return Future.value(hit);
    return _pending[path] ??= _decode(path).whenComplete(() => _pending.remove(path));
  }

  static Future<Color?> _decode(String path) async {
    try {
      final bytes = await File(path).readAsBytes();
      final codec = await ui.instantiateImageCodec(bytes, targetWidth: 12, targetHeight: 12);
      final frame = await codec.getNextFrame();
      final data = await frame.image.toByteData(format: ui.ImageByteFormat.rawRgba);
      frame.image.dispose();
      codec.dispose();
      if (data == null) return null;
      final c = vividAverage(data.buffer.asUint8List());
      if (c != null) _cache[path] = c;
      return c;
    } catch (_) {
      return null;
    }
  }

  /// Saturation-weighted average of RGBA pixels, so a colourful detail beats a grey background.
  @visibleForTesting
  static Color? vividAverage(Uint8List rgba) {
    double r = 0, g = 0, b = 0, w = 0;
    for (var i = 0; i + 3 < rgba.length; i += 4) {
      final pr = rgba[i] / 255, pg = rgba[i + 1] / 255, pb = rgba[i + 2] / 255;
      final mx = [pr, pg, pb].reduce((a, b) => a > b ? a : b);
      final mn = [pr, pg, pb].reduce((a, b) => a < b ? a : b);
      final weight = 0.05 + (mx - mn) * mx;
      r += pr * weight;
      g += pg * weight;
      b += pb * weight;
      w += weight;
    }
    if (w == 0) return null;
    final hsl = HSLColor.fromColor(
      Color.fromARGB(255, (r / w * 255).round(), (g / w * 255).round(), (b / w * 255).round()),
    );
    return hsl
        .withSaturation((hsl.saturation * 1.4).clamp(0.45, 0.9))
        .withLightness(hsl.lightness.clamp(0.42, 0.58))
        .toColor();
  }
}

/// Resolves the glow colour for a track (artwork average, else a seeded colour) and rebuilds
/// [builder] when it is ready.
class ArtworkTintBuilder extends StatefulWidget {
  const ArtworkTintBuilder({super.key, required this.path, required this.seed, required this.builder});
  final String? path;
  final String? seed;
  final Widget Function(BuildContext context, Color? tint) builder;

  @override
  State<ArtworkTintBuilder> createState() => _ArtworkTintBuilderState();
}

class _ArtworkTintBuilderState extends State<ArtworkTintBuilder> {
  Color? _tint;

  @override
  void initState() {
    super.initState();
    _resolve();
  }

  @override
  void didUpdateWidget(covariant ArtworkTintBuilder oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.path != widget.path || oldWidget.seed != widget.seed) _resolve();
  }

  void _resolve() {
    final path = widget.path;
    final seed = widget.seed;
    final fallback = seed == null ? null : ArtworkTint.fromSeed(seed);
    _tint = ArtworkTint.cached(path) ?? (path == null ? fallback : _tint ?? fallback);
    if (path != null && ArtworkTint.cached(path) == null) {
      unawaited(
        ArtworkTint.of(path).then((c) {
          if (mounted && widget.path == path) setState(() => _tint = c ?? fallback);
        }),
      );
    }
  }

  @override
  Widget build(BuildContext context) => widget.builder(context, _tint);
}
