import 'package:material_ui/material_ui.dart';

import '../src/rust/api.dart' as djx;
import '../theme/djx_theme.dart';
import 'playlist_artwork.dart';

/// What the user chose in the export dialog.
class ExportChoice {
  const ExportChoice({
    required this.format,
    required this.sampleRate,
    required this.metadata,
    this.normalizeLoudness = false,
  });
  final djx.ExportFormat format;
  final int sampleRate;
  final djx.ExportMetadata metadata;

  /// Render at −14 LUFS (streaming loudness).
  final bool normalizeLoudness;
}

/// Short format notes shown under the format picker.
String exportFormatNote(djx.ExportFormat f) => switch (f) {
  djx.ExportFormat.wav => 'Lossless, 24-bit. Largest files; best for editing or burning.',
  djx.ExportFormat.flac => 'Lossless, 24-bit, about half the size of WAV.',
  djx.ExportFormat.mp3 => 'MP3 320 kbps. Plays everywhere; about 140 MB per hour.',
  djx.ExportFormat.opus => 'Opus 160 kbps, 48 kHz. Smallest files at near-transparent quality.',
};

bool isLossy(djx.ExportFormat f) => f == djx.ExportFormat.mp3 || f == djx.ExportFormat.opus;

/// Format, sample rate and an optional metadata editor. Every export also gets the DJX credit
/// line under its comment; the dialog shows exactly what will be written.
class ExportDialog extends StatefulWidget {
  const ExportDialog({super.key, required this.playlist, required this.credit});

  final djx.PlaylistInfo playlist;
  final String credit;

  static Future<ExportChoice?> show(
    BuildContext context, {
    required djx.PlaylistInfo playlist,
    required String credit,
  }) {
    return showDialog<ExportChoice>(
      context: context,
      builder: (_) => ExportDialog(playlist: playlist, credit: credit),
    );
  }

  @override
  State<ExportDialog> createState() => _ExportDialogState();
}

class _ExportDialogState extends State<ExportDialog> {
  var _format = djx.ExportFormat.wav;
  var _rate = 44100;
  var _embedArtwork = true;
  var _normalize = false;

  /// The user flipped the loudness switch, so format changes stop choosing it for them.
  var _normalizeTouched = false;

  void _setFormat(djx.ExportFormat f) => setState(() {
    _format = f;
    // Compressed files are mostly for streaming/sharing: normalise by default.
    if (!_normalizeTouched) _normalize = isLossy(f);
  });
  late final TextEditingController _title = TextEditingController(text: widget.playlist.name);
  final TextEditingController _artist = TextEditingController();
  late final TextEditingController _album = TextEditingController(text: widget.playlist.name);
  final TextEditingController _genre = TextEditingController(text: 'DJ Mix');
  final TextEditingController _year = TextEditingController(text: '${DateTime.now().year}');
  final TextEditingController _comment = TextEditingController();

  @override
  void initState() {
    super.initState();
    // Keep the "comment written to the file" preview live.
    _comment.addListener(_refresh);
  }

  void _refresh() => setState(() {});

  @override
  void dispose() {
    _comment.removeListener(_refresh);
    for (final c in [_title, _artist, _album, _genre, _year, _comment]) {
      c.dispose();
    }
    super.dispose();
  }

  Widget _field(String label, TextEditingController c, {int lines = 1, TextInputType? keyboard, String? hint}) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: TextField(
        controller: c,
        minLines: lines,
        maxLines: lines,
        keyboardType: keyboard,
        style: const TextStyle(color: DjxColors.textPrimary, fontSize: 14),
        decoration: InputDecoration(
          labelText: label,
          hintText: hint,
          isDense: true,
          labelStyle: const TextStyle(color: DjxColors.textSecondary),
        ),
      ),
    );
  }

  void _submit() {
    Navigator.of(context).pop(
      ExportChoice(
        format: _format,
        sampleRate: _format == djx.ExportFormat.opus ? 48000 : _rate,
        normalizeLoudness: _normalize,
        metadata: djx.ExportMetadata(
          title: _title.text,
          artist: _artist.text,
          album: _album.text,
          genre: _genre.text,
          year: _year.text,
          comment: _comment.text,
          embedArtwork: _embedArtwork,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final comment = _comment.text.trim();
    return AlertDialog(
      title: const Text('Export mix'),
      content: SizedBox(
        width: 460,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                'Renders "${widget.playlist.name}" offline as one gapless file with every transition applied, '
                'plus a .cue track sheet.',
                style: DjxText.subtitle,
              ),
              const SizedBox(height: 16),
              SegmentedButton<djx.ExportFormat>(
                showSelectedIcon: false,
                segments: const [
                  ButtonSegment(value: djx.ExportFormat.wav, label: Text('WAV')),
                  ButtonSegment(value: djx.ExportFormat.flac, label: Text('FLAC')),
                  ButtonSegment(value: djx.ExportFormat.mp3, label: Text('MP3')),
                  ButtonSegment(value: djx.ExportFormat.opus, label: Text('Opus')),
                ],
                selected: {_format},
                onSelectionChanged: (s) => _setFormat(s.first),
              ),
              const SizedBox(height: 6),
              Text(exportFormatNote(_format), style: DjxText.meta),
              const SizedBox(height: 12),
              SegmentedButton<int>(
                showSelectedIcon: false,
                segments: [
                  ButtonSegment(value: 44100, label: const Text('44.1 kHz'), enabled: _format != djx.ExportFormat.opus),
                  const ButtonSegment(value: 48000, label: Text('48 kHz')),
                ],
                selected: {_format == djx.ExportFormat.opus ? 48000 : _rate},
                onSelectionChanged: (s) => setState(() => _rate = s.first),
              ),
              const SizedBox(height: 4),
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                value: _normalize,
                onChanged: (v) => setState(() {
                  _normalize = v;
                  _normalizeTouched = true;
                }),
                title: const Text('Normalise loudness (−14 LUFS)', style: DjxText.title),
                subtitle: const Text(
                  'Matches Spotify, YouTube and Apple Music. Measures the mix first, so it takes twice as long. '
                  'Peaks stay below −1 dBTP.',
                  style: DjxText.meta,
                ),
              ),
              const SizedBox(height: 8),
              Theme(
                data: Theme.of(context).copyWith(dividerColor: Colors.transparent),
                child: ExpansionTile(
                  tilePadding: EdgeInsets.zero,
                  childrenPadding: const EdgeInsets.only(top: 4),
                  title: const Text('Metadata (optional)', style: DjxText.section),
                  subtitle: const Text('Title, artist, album, artwork and comment', style: DjxText.meta),
                  children: [
                    _field('Title', _title),
                    _field('Artist', _artist, hint: 'Your DJ name'),
                    _field('Album', _album),
                    Row(
                      children: [
                        Expanded(child: _field('Genre', _genre)),
                        const SizedBox(width: 10),
                        SizedBox(width: 110, child: _field('Year', _year, keyboard: TextInputType.number)),
                      ],
                    ),
                    _field('Comment', _comment, lines: 2),
                    Row(
                      children: [
                        PlaylistArtwork(info: widget.playlist, size: 40, radius: 6),
                        const SizedBox(width: 10),
                        const Expanded(child: Text('Embed the playlist artwork', style: DjxText.subtitle)),
                        Switch(value: _embedArtwork, onChanged: (v) => setState(() => _embedArtwork = v)),
                      ],
                    ),
                  ],
                ),
              ),
              const SizedBox(height: 6),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(
                  color: const Color(0x66000000),
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(color: DjxColors.glassEdge),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Text('Comment written to the file', style: DjxText.meta),
                    const SizedBox(height: 4),
                    if (comment.isNotEmpty) Text(comment, style: DjxText.subtitle),
                    Text(widget.credit, style: DjxText.subtitle.copyWith(color: DjxColors.accent)),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Cancel')),
        FilledButton(onPressed: _submit, child: const Text('Choose folder')),
      ],
    );
  }
}
