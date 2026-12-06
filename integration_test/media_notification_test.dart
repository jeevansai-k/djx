// Plays a short mix with the OS media session active, so the system player (Android media
// notification / lock screen) can be inspected from the host while it runs:
//   flutter test integration_test/media_notification_test.dart -d <android-device>
//   adb shell dumpsys media_session      # while "[media] playing" is shown

import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:djx/src/rust/frb_generated.dart';
import 'package:djx/state/djx_controller.dart';
import 'package:djx/state/media_session.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

Uint8List _wav(double bpm, double freq, double seconds) {
  const rate = 44100;
  final n = (seconds * rate).round();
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
    ..setUint32(24, rate, Endian.little)
    ..setUint32(28, rate * 4, Endian.little)
    ..setUint16(32, 4, Endian.little)
    ..setUint16(34, 16, Endian.little);
  s(36, 'data');
  d.setUint32(40, n * 4, Endian.little);
  final period = 60 / bpm;
  for (var i = 0; i < n; i++) {
    final t = i / rate;
    final beat = t % period;
    final kick = math.exp(-beat * 14) * math.sin(2 * math.pi * (50 + 90 * math.exp(-beat * 30)) * beat);
    final v = ((0.6 * kick + 0.08 * math.sin(2 * math.pi * freq * t)).clamp(-1.0, 1.0) * 32767).round();
    d
      ..setInt16(44 + i * 4, v, Endian.little)
      ..setInt16(46 + i * 4, v, Endian.little);
  }
  return d.buffer.asUint8List();
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('media session is published while a mix plays', (tester) async {
    await RustLib.init();
    final root = await Directory.systemTemp.createTemp('djx_media_');
    final music = await Directory('${root.path}/music').create();
    await File('${music.path}/Kaito Mori - Neon Avenue.wav').writeAsBytes(_wav(124, 220, 50));
    await File('${music.path}/Ines Valla - Slow Burn.wav').writeAsBytes(_wav(125, 330, 50));

    final c = DjxController(dataDirOverride: '${root.path}/data');
    await c.init();
    await c.importPaths([music.path]);
    await c.createPlaylist('Notification check');
    await c.addToPlaylist(c.selectedPlaylistId!, c.tracks.map((t) => t.id).toList());
    await c.refreshDetail();

    final handler = await DjxAudioHandler.start(c);
    expect(handler, isNotNull);
    await c.playMix();
    await tester.runAsync(() => Future<void>.delayed(const Duration(seconds: 3)));
    expect(handler!.playbackState.value.playing, isTrue);
    expect(handler.mediaItem.value?.album, 'Notification check');
    // ignore: avoid_print
    print('[media] playing ${handler.mediaItem.value?.title}');
    await tester.runAsync(() => Future<void>.delayed(const Duration(seconds: 20)));
    c.pause();
    await tester.runAsync(() => Future<void>.delayed(const Duration(seconds: 2)));
    expect(handler.playbackState.value.playing, isFalse);
    // ignore: avoid_print
    print('[media] paused');
    await tester.runAsync(() => Future<void>.delayed(const Duration(seconds: 6)));
    c.stopPlayback();
  });
}
