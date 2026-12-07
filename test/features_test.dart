import 'dart:typed_data';

import 'package:audio_service/audio_service.dart' as as_;
import 'package:djx/src/rust/api.dart' as djx;
import 'package:djx/state/djx_controller.dart';
import 'package:djx/state/media_session.dart';
import 'package:djx/theme/djx_theme.dart';
import 'package:djx/theme/glass.dart';
import 'package:djx/widgets/cover_art.dart';
import 'package:djx/widgets/export_dialog.dart';
import 'package:djx/widgets/playlist_artwork.dart';
import 'package:djx/widgets/trim_dialog.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

djx.PlaylistInfo playlist({String? cover, List<String?> mosaic = const []}) => djx.PlaylistInfo(
  id: 7,
  name: 'Friday',
  createdAt: 0,
  trackCount: mosaic.length,
  mixEnabled: true,
  canUndoReorder: false,
  coverPath: cover,
  mosaic: mosaic,
);

djx.PlaybackState playing({bool isPlaying = true, int track = 1, double mix = 12}) => djx.PlaybackState(
  mode: djx.PlaybackMode.playlist,
  playing: isPlaying,
  buffering: false,
  finished: false,
  playlistId: 7,
  transitionIndex: -1,
  overlapProgress: 0,
  trackIndex: 0,
  trackId: track,
  trackPositionSecs: mix,
  trackDurationSecs: 200,
  mixPositionSecs: mix,
  mixDurationSecs: 600,
);

Widget host(Widget child) => MaterialApp(
  theme: buildDjxTheme(),
  home: Scaffold(body: Center(child: child)),
);

void main() {
  group('playlist artwork', () {
    for (final n in [1, 2, 3, 4]) {
      testWidgets('mosaic shows $n tile(s) for $n song(s)', (tester) async {
        await tester.pumpWidget(host(PlaylistArtwork(info: playlist(mosaic: List.filled(n, null)), size: 120)));
        expect(find.byType(CoverArt), findsNWidgets(n));
      });
    }

    testWidgets('more than four songs still uses four tiles; custom image wins', (tester) async {
      await tester.pumpWidget(host(PlaylistArtwork(info: playlist(mosaic: List.filled(4, null)), size: 120)));
      expect(find.byType(CoverArt), findsNWidgets(4));
      await tester.pumpWidget(host(PlaylistArtwork(info: playlist(cover: '/x.jpg', mosaic: List.filled(4, null)), size: 120)));
      expect(find.byType(CoverArt), findsOneWidget);
    });
  });

  testWidgets('export dialog returns metadata and shows the credit line', (tester) async {
    tester.view.physicalSize = const Size(1200, 1800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    ExportChoice? choice;
    await tester.pumpWidget(
      host(
        Builder(
          builder: (context) => TextButton(
            onPressed: () async =>
                choice = await ExportDialog.show(context, playlist: playlist(), credit: 'Created using DJX - repo'),
            child: const Text('open'),
          ),
        ),
      ),
    );
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
    expect(find.text('Created using DJX - repo'), findsOneWidget);
    await tester.tap(find.text('Metadata (optional)'));
    await tester.pumpAndSettle();
    await tester.enterText(find.widgetWithText(TextField, 'Artist'), 'DJ Jeevan');
    await tester.enterText(find.widgetWithText(TextField, 'Comment'), 'Sunset set');
    await tester.pumpAndSettle();
    expect(find.text('Sunset set'), findsNWidgets(2), reason: 'field + preview of the written comment');
    await tester.ensureVisible(find.text('Opus'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Opus'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Opus 160 kbps'), findsOneWidget);
    await tester.tap(find.text('Choose folder'));
    await tester.pumpAndSettle();
    expect(choice, isNotNull);
    expect(choice!.format, djx.ExportFormat.opus);
    expect(choice!.sampleRate, 48000, reason: 'Opus is always 48 kHz');
    expect(choice!.normalizeLoudness, isTrue, reason: 'compressed exports normalise by default');
    expect(choice!.metadata.title, 'Friday');
    expect(choice!.metadata.artist, 'DJ Jeevan');
    expect(choice!.metadata.comment, 'Sunset set');
    expect(choice!.metadata.embedArtwork, isTrue);
  });

  testWidgets('trim overview paints the kept range and handles', (tester) async {
    final len = 150 * 60;
    final wave = djx.WaveformData(
      trackId: 1,
      peaksPerSecond: 150,
      low: Uint8List.fromList(List.generate(len, (i) => (i * 7) % 255)),
      mid: Uint8List.fromList(List.generate(len, (i) => (i * 3) % 200)),
      high: Uint8List.fromList(List.generate(len, (i) => (i * 5) % 120)),
      beats: Float64List.fromList(List.generate(120, (i) => i * 0.5)),
      downbeats: Float64List.fromList(List.generate(30, (i) => i * 2.0)),
      durationSecs: 60,
      bpm: 120,
      beatPeriod: 0.5,
      firstBeat: 0,
      vocal: Uint8List(0),
      vocalRate: 10,
    );
    final playhead = ValueNotifier<double?>(20);
    await tester.pumpWidget(
      host(
        CustomPaint(
          size: const Size(600, 130),
          painter: TrimOverviewPainter(wave: wave, duration: 60, start: 10, end: 40, playhead: playhead),
        ),
      ),
    );
    playhead.value = 25;
    await tester.pump();
    expect(tester.takeException(), isNull);
  });

  group('glass', () {
    test('artwork tint favours the colourful pixels', () {
      // Three grey pixels and one saturated red one.
      final rgba = Uint8List.fromList([128, 128, 128, 255, 120, 120, 120, 255, 140, 140, 140, 255, 230, 20, 30, 255]);
      final c = ArtworkTint.vividAverage(rgba)!;
      final hsl = HSLColor.fromColor(c);
      expect(hsl.hue < 20 || hsl.hue > 340, isTrue, reason: 'reddish, got ${hsl.hue}');
      expect(hsl.saturation, greaterThanOrEqualTo(0.45));
      expect(ArtworkTint.fromSeed('Neon Avenue'), ArtworkTint.fromSeed('Neon Avenue'));
    });

    testWidgets('glass falls back to a solid fill when high contrast is on', (tester) async {
      Widget app(bool hc) => MaterialApp(
        home: MediaQuery(
          data: MediaQueryData(highContrast: hc),
          child: const AmbientBackground(
            child: Center(child: Glass(child: SizedBox(width: 100, height: 40))),
          ),
        ),
      );
      await tester.pumpWidget(app(false));
      expect(find.byType(BackdropFilter), findsOneWidget);
      await tester.pumpWidget(app(true));
      expect(find.byType(BackdropFilter), findsNothing);
    });
  });

  group('media session', () {
    test('mirrors playback state and track info for the system player', () async {
      final c = DjxController();
      c.tracks = [
        djx.TrackInfo(
          id: 1,
          path: '/m/a.flac',
          title: 'Night Drive',
          artist: 'Kaito',
          album: '',
          durationSecs: 200,
          codec: 'FLAC',
          bitrateKbps: 900,
          sampleRate: 44100,
          channels: 2,
          bpm: 124,
          camelot: '8A',
          keyName: 'A minor',
          analysis: djx.AnalysisState.ready,
        ),
      ];
      c.playlists = [playlist()];
      final h = DjxAudioHandler(c);
      c.playback.value = playing();
      expect(h.mediaItem.value?.title, 'Night Drive');
      expect(h.mediaItem.value?.artist, 'Kaito');
      expect(h.mediaItem.value?.album, 'Friday');
      expect(h.mediaItem.value?.duration, const Duration(seconds: 600));
      final st = h.playbackState.value;
      expect(st.playing, isTrue);
      expect(st.processingState, as_.AudioProcessingState.ready);
      expect(st.updatePosition, const Duration(seconds: 12));
      expect(st.controls.map((m) => m.action), [
        as_.MediaAction.skipToPrevious,
        as_.MediaAction.pause,
        as_.MediaAction.skipToNext,
        as_.MediaAction.stop,
      ]);
      c.playback.value = playing(isPlaying: false);
      expect(h.playbackState.value.playing, isFalse);
      expect(h.playbackState.value.controls[1].action, as_.MediaAction.play);
      c.playback.value = djx.PlaybackState(
        mode: djx.PlaybackMode.idle,
        playing: false,
        buffering: false,
        finished: false,
        playlistId: -1,
        transitionIndex: -1,
        overlapProgress: 0,
        trackIndex: -1,
        trackId: -1,
        trackPositionSecs: 0,
        trackDurationSecs: 0,
        mixPositionSecs: 0,
        mixDurationSecs: 0,
      );
      expect(h.mediaItem.value, isNull);
      expect(h.playbackState.value.processingState, as_.AudioProcessingState.idle);
    });
  });
}
