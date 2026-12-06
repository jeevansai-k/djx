import 'package:material_ui/material_ui.dart';

import '../src/rust/api.dart' as djx;
import 'cover_art.dart';

/// Playlist artwork: the user's custom image, otherwise a mosaic of the first songs' covers
/// (1 fills the tile, 2 split it, 3 are one large + two small, 4 make a 2x2 grid).
class PlaylistArtwork extends StatelessWidget {
  const PlaylistArtwork({super.key, required this.info, required this.size, this.radius = 10});

  final djx.PlaylistInfo info;
  final double size;
  final double radius;

  @override
  Widget build(BuildContext context) {
    final custom = info.coverPath;
    if (custom != null) return CoverArt(path: custom, size: size, radius: radius, seed: info.name);
    final covers = info.mosaic;
    if (covers.isEmpty) return CoverArt(path: null, size: size, radius: radius, seed: info.name);
    return ClipRRect(
      borderRadius: BorderRadius.circular(radius),
      child: SizedBox.square(
        dimension: size,
        child: MosaicLayout(covers: covers, size: size, seed: info.name),
      ),
    );
  }
}

/// The 1-4 tile layout (no clipping/rounding of its own).
class MosaicLayout extends StatelessWidget {
  const MosaicLayout({super.key, required this.covers, required this.size, this.seed = ''});

  final List<String?> covers;
  final double size;
  final String seed;

  Widget _tile(int i, double w, double h) => SizedBox(
    width: w,
    height: h,
    child: FittedBox(
      fit: BoxFit.cover,
      clipBehavior: Clip.hardEdge,
      child: CoverArt(path: covers[i], size: w > h ? w : h, radius: 0, seed: '$seed$i'),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final half = size / 2;
    switch (covers.length) {
      case 1:
        return _tile(0, size, size);
      case 2:
        return Row(children: [_tile(0, half, size), _tile(1, half, size)]);
      case 3:
        return Row(
          children: [
            _tile(0, half, size),
            Column(children: [_tile(1, half, half), _tile(2, half, half)]),
          ],
        );
      default:
        return Column(
          children: [
            Row(children: [_tile(0, half, half), _tile(1, half, half)]),
            Row(children: [_tile(2, half, half), _tile(3, half, half)]),
          ],
        );
    }
  }
}
