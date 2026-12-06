import 'dart:io';

import 'package:material_ui/material_ui.dart';

import '../theme/djx_theme.dart';

/// Rounded square album art from the Rust-side thumbnail cache, with a generated fallback.
class CoverArt extends StatelessWidget {
  const CoverArt({super.key, required this.path, this.size = 44, this.radius = 8, this.seed = ''});

  final String? path;
  final double size;
  final double radius;

  /// Used to pick a stable fallback colour.
  final String seed;

  @override
  Widget build(BuildContext context) {
    final p = path;
    final dpr = MediaQuery.maybeDevicePixelRatioOf(context) ?? 1.0;
    final Widget child = p != null
        ? Image.file(
            File(p),
            width: size,
            height: size,
            fit: BoxFit.cover,
            cacheWidth: (size * dpr).round(),
            gaplessPlayback: true,
            errorBuilder: (_, _, _) => _Fallback(size: size, seed: seed),
          )
        : _Fallback(size: size, seed: seed);
    return ClipRRect(
      borderRadius: BorderRadius.circular(radius),
      child: SizedBox.square(dimension: size, child: child),
    );
  }
}

class _Fallback extends StatelessWidget {
  const _Fallback({required this.size, required this.seed});
  final double size;
  final String seed;

  @override
  Widget build(BuildContext context) {
    const palette = [Color(0xFF1E3A8A), Color(0xFF7C2D12), Color(0xFF14532D), Color(0xFF581C87), Color(0xFF134E4A)];
    final base = palette[seed.hashCode.abs() % palette.length];
    return Container(
      decoration: BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [base, DjxColors.elevated],
        ),
      ),
      child: Icon(Icons.music_note_rounded, size: size * 0.45, color: DjxColors.textSecondary),
    );
  }
}
