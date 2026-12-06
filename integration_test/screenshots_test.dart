// Renders the real app (Rust core + UI) with a seeded library and saves screenshots to
// docs/screenshots/. Run on a desktop device:
//   flutter test integration_test/screenshots_test.dart -d linux

import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:djx/main.dart';
import 'package:djx/src/rust/api.dart' as djx;
import 'package:djx/src/rust/frb_generated.dart';
import 'package:djx/state/djx_controller.dart';
import 'package:djx/widgets/export_dialog.dart';
import 'package:djx/widgets/trim_dialog.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:material_ui/material_ui.dart';

const _rate = 44100;

Uint8List _wav(double bpm, List<double> chord, double seconds, int seed) {
  final n = (seconds * _rate).round();
  final pcm = Float64List(n);
  final period = 60.0 / bpm;
  final rnd = math.Random(seed);
  var beat = 0;
  for (var t0 = 0.1; t0 < seconds; t0 += period, beat++) {
    final start = (t0 * _rate).round();
    var phase = 0.0;
    for (var i = 0; i < (0.3 * _rate).round() && start + i < n; i++) {
      final t = i / _rate;
      phase += 2 * math.pi * (48 + 110 * math.exp(-t * 28)) / _rate;
      pcm[start + i] += 0.75 * math.exp(-t * 9) * math.sin(phase);
    }
    // Off-beat hats and a clap on 2 & 4.
    final hat = ((t0 + period / 2) * _rate).round();
    for (var i = 0; i < (0.05 * _rate).round() && hat + i < n; i++) {
      pcm[hat + i] += 0.18 * (rnd.nextDouble() * 2 - 1) * math.exp(-i / _rate * 70);
    }
    if (beat % 2 == 1) {
      for (var i = 0; i < (0.12 * _rate).round() && start + i < n; i++) {
        pcm[start + i] += 0.22 * (rnd.nextDouble() * 2 - 1) * math.exp(-i / _rate * 25);
      }
    }
  }
  for (var i = 0; i < n; i++) {
    final t = i / _rate;
    final swell = 0.5 + 0.5 * math.sin(2 * math.pi * t / 16);
    var pad = 0.0;
    for (final f in chord) {
      pad += math.sin(2 * math.pi * f * t) + 0.3 * math.sin(4 * math.pi * f * t);
    }
    pcm[i] += 0.045 * pad * (0.4 + 0.6 * swell);
  }
  final d = ByteData(44 + n * 4);
  void s(int o, String v) {
    for (var i = 0; i < v.length; i++) {
      d.setUint8(o + i, v.codeUnitAt(i));
    }
  }

  s(0, 'RIFF');
  d.setUint32(4, 36 + n * 4, Endian.little);
  s(8, 'WAVE');
  s(12, 'fmt ');
  d
    ..setUint32(16, 16, Endian.little)
    ..setUint16(20, 1, Endian.little)
    ..setUint16(22, 2, Endian.little)
    ..setUint32(24, _rate, Endian.little)
    ..setUint32(28, _rate * 4, Endian.little)
    ..setUint16(32, 4, Endian.little)
    ..setUint16(34, 16, Endian.little);
  s(36, 'data');
  d.setUint32(40, n * 4, Endian.little);
  for (var i = 0; i < n; i++) {
    final v = (pcm[i].clamp(-1.0, 1.0) * 32767).round();
    d
      ..setInt16(44 + i * 4, v, Endian.little)
      ..setInt16(46 + i * 4, v, Endian.little);
  }
  return d.buffer.asUint8List();
}

/// Folder artwork (cover.png) painted with dart:ui.
Future<Uint8List> _cover(Color a, Color b) async {
  final rec = ui.PictureRecorder();
  final c = Canvas(rec);
  const size = 400.0;
  c.drawRect(
    const Rect.fromLTWH(0, 0, size, size),
    Paint()..shader = ui.Gradient.linear(Offset.zero, const Offset(size, size), [a, b]),
  );
  for (var i = 0; i < 6; i++) {
    c.drawCircle(
      Offset(size * 0.7, size * 0.3),
      40.0 + i * 38,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3
        ..color = const Color(0x33FFFFFF),
    );
  }
  final img = await rec.endRecording().toImage(size.toInt(), size.toInt());
  final bytes = await img.toByteData(format: ui.ImageByteFormat.png);
  return bytes!.buffer.asUint8List();
}

Future<void> _shot(WidgetTester tester, GlobalKey key, String name) async {
  await tester.runAsync(() async {
    final boundary = key.currentContext!.findRenderObject()! as RenderRepaintBoundary;
    final image = await boundary.toImage(pixelRatio: 1.0);
    final png = await image.toByteData(format: ui.ImageByteFormat.png);
    // Desktop: into the repo. Android: shared Pictures/djx (adb pull /sdcard/Pictures/djx).
    final dir = Platform.isAndroid
        ? '/sdcard/Pictures/djx'
        : (Platform.isIOS ? '${Directory.systemTemp.path}/screenshots' : 'docs/screenshots');
    final out = File('$dir/${Platform.isAndroid ? 'android_' : ''}$name.png');
    // ignore: avoid_print
    print('[shot] ${out.path}');
    await out.parent.create(recursive: true);
    await out.writeAsBytes(png!.buffer.asUint8List());
  });
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('capture library and transition editor', (tester) async {
    await RustLib.init();
    final root = await Directory.systemTemp.createTemp('djx_shots_');
    final tracks = [
      ('Neon Avenue', 'Kaito Mori', 124.0, [220.0, 261.63, 329.63], const Color(0xFF1D4ED8), const Color(0xFF9333EA)),
      ('Slow Burn', 'Ines Valla', 126.0, [164.81, 196.0, 246.94], const Color(0xFFC2410C), const Color(0xFF7C2D12)),
      ('Afterglow', 'Kaito Mori', 125.0, [196.0, 246.94, 293.66], const Color(0xFF047857), const Color(0xFF0E7490)),
      (
        'Night Signal',
        'Odd Frequency',
        128.0,
        [174.61, 220.0, 261.63],
        const Color(0xFFBE185D),
        const Color(0xFF1E1B4B),
      ),
    ];
    var i = 0;
    for (final t in tracks) {
      final dir = await Directory('${root.path}/music/${t.$1}').create(recursive: true);
      await File('${dir.path}/${t.$2} - ${t.$1}.wav').writeAsBytes(_wav(t.$3, t.$4, 75, i++));
      final cover = await tester.runAsync(() => _cover(t.$5, t.$6));
      await File('${dir.path}/cover.png').writeAsBytes(cover!);
    }

    final controller = DjxController(dataDirOverride: '${root.path}/data');
    await controller.init();
    await controller.importPaths(['${root.path}/music']);
    await controller.createPlaylist('Friday Warm-up');
    await controller.addToPlaylist(controller.selectedPlaylistId!, controller.tracks.map((t) => t.id).toList());
    await controller.refreshDetail();

    final key = GlobalKey();
    await tester.pumpWidget(
      RepaintBoundary(
        key: key,
        child: DjxApp(controller: controller),
      ),
    );
    for (var f = 0; f < 20; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 400)));
    await tester.pump(const Duration(milliseconds: 50));
    await _shot(tester, key, 'playlist_mix');

    // All tracks list.
    await controller.selectPlaylist(null);
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'all_tracks');
    await controller.selectPlaylist(controller.playlists.first.id);
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }

    // Trim editor and export dialog.
    final d = controller.detail!;
    BuildContext app() => tester.element(find.byType(Scaffold).first);
    unawaited(TrimDialog.show(
      app(),
      controller,
      d.tracks.first,
      const djx.TrimRange(trimmed: true, startSecs: 8, endSecs: 52),
    ));
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 600)));
    for (var f = 0; f < 12; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'trim');
    Navigator.of(app(), rootNavigator: true).pop();
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    unawaited(ExportDialog.show(app(), playlist: d.info, credit: djx.exportCredit()));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await tester.tap(find.text('Metadata (optional)'));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'export');
    Navigator.of(app(), rootNavigator: true).pop();
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }

    // Now-playing bar while the mix plays.
    await controller.playMix();
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 1200)));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'now_playing');
    controller.stopPlayback();
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }

    await tester.tap(find.textContaining('bars •').first);
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 800)));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'transition_editor');

    await tester.tap(find.text('Rise'));
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await _shot(tester, key, 'transition_editor_rise');

    await tester.pageBack();
    for (var f = 0; f < 10; f++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    await tester.pumpWidget(const SizedBox.shrink());
    controller.dispose();
    await root.delete(recursive: true);
  });
}
