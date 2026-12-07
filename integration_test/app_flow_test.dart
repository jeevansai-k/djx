// End-to-end test of the real app stack on a desktop device:
//   flutter test integration_test/app_flow_test.dart -d linux
//
// Synthesises three tracks (different tempos and keys), then drives the Rust core through the
// generated bridge: import + analysis, playlists, Smart Reorder, transitions/presets, live audition
// on the audio device (when one exists) and offline export.

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:djx/src/rust/api.dart' as djx;
import 'package:djx/src/rust/frb_generated.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart' show Int64List;
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

const _rate = 44100;

/// Kick on every beat plus a sustained triad, 16-bit stereo WAV.
Uint8List _track({required double bpm, required List<double> chord, required double seconds}) {
  final n = (seconds * _rate).round();
  final pcm = Float64List(n);
  final period = 60.0 / bpm;
  for (var t0 = 0.08; t0 < seconds; t0 += period) {
    final start = (t0 * _rate).round();
    var phase = 0.0;
    for (var i = 0; i < (0.25 * _rate).round() && start + i < n; i++) {
      final t = i / _rate;
      phase += 2 * math.pi * (50 + 100 * math.exp(-t * 30)) / _rate;
      pcm[start + i] += 0.7 * math.exp(-t * 12) * math.sin(phase);
    }
  }
  for (var i = 0; i < n; i++) {
    final t = i / _rate;
    var pad = 0.0;
    for (final f in chord) {
      pad += math.sin(2 * math.pi * f * t);
    }
    pcm[i] += 0.05 * pad;
  }
  final data = ByteData(44 + n * 4);
  void ascii(int o, String s) {
    for (var i = 0; i < s.length; i++) {
      data.setUint8(o + i, s.codeUnitAt(i));
    }
  }

  ascii(0, 'RIFF');
  data.setUint32(4, 36 + n * 4, Endian.little);
  ascii(8, 'WAVE');
  ascii(12, 'fmt ');
  data.setUint32(16, 16, Endian.little);
  data.setUint16(20, 1, Endian.little);
  data.setUint16(22, 2, Endian.little);
  data.setUint32(24, _rate, Endian.little);
  data.setUint32(28, _rate * 4, Endian.little);
  data.setUint16(32, 4, Endian.little);
  data.setUint16(34, 16, Endian.little);
  ascii(36, 'data');
  data.setUint32(40, n * 4, Endian.little);
  for (var i = 0; i < n; i++) {
    final v = (pcm[i].clamp(-1.0, 1.0) * 32767).round();
    data.setInt16(44 + i * 4, v, Endian.little);
    data.setInt16(46 + i * 4, v, Endian.little);
  }
  return data.buffer.asUint8List();
}

void _step(String name) {
  // ignore: avoid_print
  print('[e2e] ${DateTime.now().toIso8601String()} $name');
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    await RustLib.init();
  });

  testWidgets('import → analyse → playlist → reorder → transition → audition → export', (tester) async {
    final root = await Directory.systemTemp.createTemp('djx_e2e_');
    final music = await Directory('${root.path}/music').create();
    // 8A (A minor) 124 bpm, 8B (C major) 126 bpm, 9A (E minor) 125 bpm.
    final specs = {
      'Am 124': (124.0, [220.0, 261.63, 329.63]),
      'C 126': (126.0, [261.63, 329.63, 392.0]),
      'Em 125': (125.0, [164.81, 196.0, 246.94]),
    };
    for (final e in specs.entries) {
      await File('${music.path}/${e.key}.wav').writeAsBytes(_track(bpm: e.value.$1, chord: e.value.$2, seconds: 45));
    }
    // Exercise compressed formats through the same import path when ffmpeg is available.
    final hasFfmpeg =
        (await Process.run('ffmpeg', ['-version']).catchError((Object _) => ProcessResult(0, 1, '', ''))).exitCode == 0;
    if (hasFfmpeg) {
      await Process.run('ffmpeg', [
        '-v',
        'error',
        '-y',
        '-i',
        '${music.path}/C 126.wav',
        '-c:a',
        'libmp3lame',
        '-b:a',
        '192k',
        '${music.path}/C 126.mp3',
      ]);
      await File('${music.path}/C 126.wav').delete();
      await Process.run('ffmpeg', [
        '-v',
        'error',
        '-y',
        '-i',
        '${music.path}/Em 125.wav',
        '-c:a',
        'flac',
        '${music.path}/Em 125.flac',
      ]);
      await File('${music.path}/Em 125.wav').delete();
    }

    _step('init');
    await djx.initDjx(dataDir: '${root.path}/data');
    _step('import');
    final events = await djx.importPaths(paths: [music.path]).toList();
    expect(events.last.kind, djx.ImportEventKind.done);
    expect(events.where((e) => e.kind == djx.ImportEventKind.analyzed).length, 3);
    expect(events.where((e) => e.kind == djx.ImportEventKind.failed), isEmpty);

    final tracks = await djx.listTracks();
    expect(tracks.length, 3);
    final byTitle = {for (final t in tracks) t.title: t};
    expect(byTitle['Am 124']!.bpm, closeTo(124, 0.3));
    expect(byTitle['Am 124']!.camelot, '8A');
    expect(byTitle['C 126']!.bpm, closeTo(126, 0.3));
    expect(byTitle['C 126']!.camelot, '8B');
    expect(byTitle['Em 125']!.camelot, '9A');
    if (hasFfmpeg) {
      expect(byTitle['C 126']!.codec, 'MP3');
      expect(byTitle['Em 125']!.codec, 'FLAC');
    }

    _step('waveform');
    final wave = await djx.getWaveform(trackId: byTitle['Am 124']!.id);
    expect(wave.peaksPerSecond, 150);
    expect(wave.low.length, closeTo(45 * 150, 3));
    expect(wave.beats.length, greaterThan(80));

    // Playlist in a deliberately poor harmonic order: 8B, 9A, 8A.
    final p = await djx.createPlaylist(name: 'E2E Mix');
    final order = [byTitle['C 126']!.id, byTitle['Em 125']!.id, byTitle['Am 124']!.id];
    var detail = await djx.addTracksToPlaylist(playlistId: p.id, trackIds: Int64List.fromList(order));
    expect(detail.tracks.length, 3);
    expect(detail.transitions.length, 2);
    expect(detail.mixDurationSecs, lessThan(135));

    _step('reorder');
    final reorder = await djx.smartReorderPlaylist(playlistId: p.id);
    expect(reorder.scoreAfter, greaterThanOrEqualTo(reorder.scoreBefore));
    expect(reorder.detail.info.canUndoReorder, reorder.changed);
    if (reorder.changed) {
      final undone = await djx.undoSmartReorder(playlistId: p.id);
      expect(undone.tracks.map((t) => t.id).toList(), order);
      await djx.smartReorderPlaylist(playlistId: p.id);
    }

    // Trims: play only part of the first song; the mix gets shorter, then restore it.
    _step('trim');
    final before = await djx.getPlaylist(playlistId: p.id);
    final first = before.tracks.first;
    final trimmed = await djx.setTrim(playlistId: p.id, trackId: first.id, startSecs: 4, endSecs: 30);
    expect(trimmed.trims.first.trimmed, isTrue);
    expect(trimmed.trims.first.startSecs, 4);
    expect(trimmed.mixDurationSecs, lessThan(before.mixDurationSecs - 10));
    final restored = await djx.clearTrim(playlistId: p.id, trackId: first.id);
    expect(restored.trims.first.trimmed, isFalse);
    expect(restored.mixDurationSecs, closeTo(before.mixDurationSecs, 0.5));

    // Playlist artwork: mosaic of the first songs by default; custom image; back to mosaic.
    _step('cover');
    expect(restored.info.mosaic.length, 3);
    expect(restored.info.coverPath, isNull);
    final png = File('${root.path}/cover.png');
    await png.writeAsBytes(base64Decode(
        'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGP8z8DAwMDAxMDAwMDAAAANHQEDasKb6QAAAABJRU5ErkJggg=='));
    final withCover = await djx.setPlaylistCover(playlistId: p.id, imagePath: png.path);
    expect(withCover.info.coverPath, isNotNull);
    expect(File(withCover.info.coverPath!).existsSync(), isTrue);
    final noCover = await djx.clearPlaylistCover(playlistId: p.id);
    expect(noCover.info.coverPath, isNull);

    // Transitions: default Auto, then a saved Rise preset at 4 bars with a slip.
    _step('transition');
    final view = await djx.getTransition(playlistId: p.id, index: 0);
    expect(view.beatmatched, isTrue);
    expect(view.spec.preset, djx.TransitionPreset.auto);
    expect(view.overlapSecs, greaterThan(0));
    final rise = djx.buildPreset(
      playlistId: p.id,
      index: 0,
      preset: djx.TransitionPreset.rise,
      bars: 4,
      incomingOffsetBeats: 2,
    );
    final saved = await djx.saveTransition(playlistId: p.id, index: 0, spec: rise);
    expect(saved.saved, isTrue);
    expect(saved.spec.bars, 4);
    expect(saved.spec.incomingOffsetBeats, 2);
    detail = await djx.getPlaylist(playlistId: p.id);
    expect(detail.transitions.first.bars, 4);
    expect(detail.transitions.first.preset, djx.TransitionPreset.rise);

    // Live audition when an audio device is present.
    _step('engine');
    final engine = await djx.engineInfo();
    _step('engine ready: ${engine.available} ${engine.deviceName} ${engine.error}');
    if (engine.available) {
      final states = <djx.PlaybackState>[];
      final closed = Completer<void>();
      final sub = djx.playbackEvents().listen(states.add, onDone: closed.complete);
      _step('audition start');
      await djx.auditionTransition(playlistId: p.id, index: 0, spec: saved.spec, startProgress: 0.25);
      _step('audition started');
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 2500)));
      _step('waited');
      djx.updateAudition(
        spec: djx.buildPreset(
          playlistId: p.id,
          index: 0,
          preset: djx.TransitionPreset.fade,
          bars: 4,
          incomingOffsetBeats: 0,
        ),
      );
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 500)));

      // Pause freezes the playhead; resume continues from the same spot; seek jumps.
      _step('pause');
      djx.playbackPause();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
      final paused = states.last;
      expect(paused.playing, isFalse);
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 400)));
      expect(states.last.overlapProgress, closeTo(paused.overlapProgress, 1e-6), reason: 'frozen while paused');
      _step('resume');
      djx.playbackPlay();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 500)));
      final resumed = states.last;
      expect(resumed.playing, isTrue);
      final moved = (resumed.overlapProgress - paused.overlapProgress + 1) % 1;
      expect(moved, inInclusiveRange(0.01, 0.2), reason: 'continues from the paused position');
      _step('seek');
      djx.playbackSeekProgress(progress: 0.8);
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 300)));
      expect(states.last.overlapProgress, inInclusiveRange(0.8, 0.95));
      _step('stop');
      djx.playbackStop();
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 200)));
      // Ending the stream from Rust completes it on the Dart side.
      djx.stopPlaybackEvents();
      await tester.runAsync(() => closed.future.timeout(const Duration(seconds: 3)));
      await sub.cancel();
      _step('events closed');
      final audition = states.where((s) => s.mode == djx.PlaybackMode.audition && s.playing).toList();
      expect(audition, isNotEmpty, reason: 'audition never started (states: ${states.length})');
      expect(audition.map((s) => s.overlapProgress).toSet().length, greaterThan(5), reason: 'playhead did not move');
      expect(audition.every((s) => s.error == null), isTrue);
    } else {
      // ignore: avoid_print
      print('No audio output device: skipped live audition (${engine.error})');
    }

    // Offline export (FLAC) with cue sheet.
    final out = await Directory('${root.path}/out').create();
    _step('export');
    final exportEvents = await djx
        .exportMix(
          playlistId: p.id,
          outputPath: '${out.path}/E2E Mix.flac',
          format: djx.ExportFormat.flac,
          sampleRate: 44100,
          normalizeLoudness: false,
          metadata: const djx.ExportMetadata(
            title: 'E2E Mix',
            artist: 'DJX Test',
            album: '',
            genre: 'DJ Mix',
            year: '2026',
            comment: 'Integration test',
            embedArtwork: true,
          ),
        )
        .toList();
    final last = exportEvents.last;
    expect(last.error, isNull);
    expect(last.done, isTrue);
    expect(File(last.audioPath!).lengthSync(), greaterThan(100000));
    expect(last.durationSecs, closeTo(detail.mixDurationSecs, 0.5));
    final cue = await File(last.cuePath!).readAsString();
    expect('TRACK '.allMatches(cue).length, 3);

    // Compressed export, normalised to streaming loudness.
    _step('export mp3');
    const tags = djx.ExportMetadata(
      title: 'E2E Mix',
      artist: 'DJX Test',
      album: '',
      genre: 'DJ Mix',
      year: '2026',
      comment: '',
      embedArtwork: false,
    );
    final mp3 = (await djx
            .exportMix(
              playlistId: p.id,
              outputPath: '${out.path}/E2E Mix',
              format: djx.ExportFormat.mp3,
              sampleRate: 44100,
              normalizeLoudness: true,
              metadata: tags,
            )
            .toList())
        .last;
    expect(mp3.error, isNull);
    expect(mp3.audioPath, endsWith('.mp3'));
    expect(mp3.loudnessLufs, isNotNull);
    expect(mp3.loudnessLufs!, lessThanOrEqualTo(-13.7), reason: 'never louder than the target');
    expect(File(mp3.audioPath!).lengthSync(), lessThan(File(last.audioPath!).lengthSync()));
    expect(await File(mp3.cuePath!).readAsString(), contains('E2E Mix.mp3" MP3'));

    await root.delete(recursive: true);
  });
}
