import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/mix_models.dart';
import '../src/rust/api.dart' as djx;
import '../state/djx_controller.dart';
import '../theme/djx_theme.dart';
import '../theme/glass.dart';
import '../widgets/cover_art.dart';
import '../widgets/export_dialog.dart';
import '../widgets/playback_widgets.dart';
import '../widgets/playlist_artwork.dart';
import '../widgets/smooth_scroll.dart';
import '../widgets/transition_badge.dart';
import '../widgets/trim_dialog.dart';
import 'transition_editor_screen.dart';

/// Library + playlists: importing, Mix toggle, Smart Reorder (with undo), export, playback.
class LibraryPlaylistScreen extends StatefulWidget {
  const LibraryPlaylistScreen({super.key, required this.controller});
  final DjxController controller;

  @override
  State<LibraryPlaylistScreen> createState() => _LibraryPlaylistScreenState();
}

class _LibraryPlaylistScreenState extends State<LibraryPlaylistScreen> {
  StreamSubscription<String>? _messages;
  final Set<int> _selected = {};
  final GlobalKey<ScaffoldState> _scaffold = GlobalKey();
  final LenisScrollController _playlistScroll = LenisScrollController();
  final LenisScrollController _libraryScroll = LenisScrollController();
  final LenisScrollController _sidebarScroll = LenisScrollController();

  /// Height of the floating glass stack at the bottom (selection bar + now playing), so lists
  /// can scroll their last rows clear of it.
  final ValueNotifier<double> _bottomStack = ValueNotifier(0);

  static const double _barHeight = 60;
  static const double _sidebarWidth = 264;

  DjxController get _c => widget.controller;

  @override
  void initState() {
    super.initState();
    _messages = _c.messages.listen((m) {
      if (!mounted) return;
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            content: Text(m),
            duration: const Duration(seconds: 4),
            // Float above the glass now-playing card instead of under it.
            margin: EdgeInsets.fromLTRB(16, 0, 16, _bottomStack.value + 20 + MediaQuery.paddingOf(context).bottom),
          ),
        );
    });
  }

  @override
  void dispose() {
    _messages?.cancel();
    _playlistScroll.dispose();
    _libraryScroll.dispose();
    _sidebarScroll.dispose();
    _bottomStack.dispose();
    super.dispose();
  }

  Future<void> _openTransition(int index) async {
    final id = _c.selectedPlaylistId;
    if (id == null) return;
    await Navigator.of(context).push(
      PageRouteBuilder<void>(
        transitionDuration: const Duration(milliseconds: 320),
        reverseTransitionDuration: const Duration(milliseconds: 220),
        pageBuilder: (_, _, _) => TransitionEditorScreen(controller: _c, playlistId: id, index: index),
        transitionsBuilder: (context, animation, secondary, child) {
          final curved = CurvedAnimation(
            parent: animation,
            curve: Curves.easeOutCubic,
            reverseCurve: Curves.easeInCubic,
          );
          return FadeTransition(
            opacity: curved,
            child: SlideTransition(
              position: Tween(begin: const Offset(0, 0.035), end: Offset.zero).animate(curved),
              child: child,
            ),
          );
        },
      ),
    );
    await _c.refreshDetail();
  }

  Future<String?> _askName({required String title, String initial = '', String action = 'Create'}) {
    final ctrl = TextEditingController(text: initial);
    return showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(title),
        content: TextField(
          controller: ctrl,
          autofocus: true,
          decoration: const InputDecoration(hintText: 'Playlist name'),
          onSubmitted: (v) => Navigator.of(context).pop(v),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.of(context).pop(ctrl.text), child: Text(action)),
        ],
      ),
    ).whenComplete(ctrl.dispose);
  }

  Future<void> _newPlaylist() async {
    final name = await _askName(title: 'New playlist');
    if (name == null) return;
    await _c.createPlaylist(name);
    _scaffold.currentState?.closeDrawer();
  }

  Future<void> _renamePlaylist(djx.PlaylistInfo p) async {
    final name = await _askName(title: 'Rename playlist', initial: p.name, action: 'Rename');
    if (name == null || name.trim().isEmpty) return;
    await _c.renamePlaylist(p.id, name);
  }

  Future<void> _deletePlaylist(djx.PlaylistInfo p) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Delete playlist?'),
        content: Text('"${p.name}" and its saved transitions will be removed. Tracks stay in your library.'),
        actions: [
          TextButton(onPressed: () => Navigator.of(context).pop(false), child: const Text('Cancel')),
          FilledButton(
            style: FilledButton.styleFrom(backgroundColor: DjxColors.danger),
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('Delete'),
          ),
        ],
      ),
    );
    if (ok == true) await _c.deletePlaylist(p.id);
  }

  Future<void> _addSelectedTo(int? playlistId) async {
    final ids = _selected.toList();
    if (ids.isEmpty) return;
    var target = playlistId;
    if (target == null) {
      final name = await _askName(title: 'New playlist');
      if (name == null) return;
      final created = await djx.createPlaylist(name: name);
      target = created.id;
    }
    await _c.addToPlaylist(target, ids);
    setState(_selected.clear);
    _c.toast('Added ${ids.length} track${ids.length == 1 ? '' : 's'}');
    await _c.refreshLibrary();
  }

  Future<void> _export() async {
    final d = _c.detail;
    if (d == null || d.tracks.isEmpty) return;
    final choice = await ExportDialog.show(context, playlist: d.info, credit: djx.exportCredit());
    if (choice == null) return;
    final folder = await _c.chooseExportFolder();
    if (folder == null) return;
    await _c.exportMix(
      folder: folder,
      format: choice.format,
      sampleRate: choice.sampleRate,
      metadata: choice.metadata,
      normalizeLoudness: choice.normalizeLoudness,
    );
    if (!mounted) return;
    await showDialog<void>(
      context: context,
      barrierDismissible: false,
      builder: (context) => ValueListenableBuilder<ExportProgress?>(
        valueListenable: _c.exportProgress,
        builder: (context, p, _) {
          final done = p?.done ?? false;
          return AlertDialog(
            title: Text(done ? (p?.error == null ? 'Mix exported' : 'Export failed') : 'Rendering mix…'),
            content: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (!done) ...[
                  LinearProgressIndicator(value: p?.progress),
                  const SizedBox(height: 8),
                  Text(
                    '${((p?.progress ?? 0) * 100).toStringAsFixed(0)}%'
                    '${(p?.normalizing ?? false) ? ((p?.progress ?? 0) < 0.5 ? ' · measuring loudness' : ' · writing at −14 LUFS') : ''}',
                    style: DjxText.meta,
                  ),
                ] else if (p?.error != null)
                  Text(p!.error!, style: const TextStyle(color: DjxColors.danger))
                else ...[
                  SelectableText(p?.audioPath ?? '', style: DjxText.subtitle),
                  const SizedBox(height: 6),
                  SelectableText(p?.cuePath ?? '', style: DjxText.meta),
                  if (p?.loudnessLufs != null) ...[
                    const SizedBox(height: 10),
                    Text('Loudness ${p!.loudnessLufs!.toStringAsFixed(1)} LUFS', style: DjxText.meta),
                  ],
                ],
              ],
            ),
            actions: [
              if (!done)
                TextButton(onPressed: _c.cancelExport, child: const Text('Cancel'))
              else
                FilledButton(
                  onPressed: () {
                    _c.clearExport();
                    Navigator.of(context).pop();
                  },
                  child: const Text('Close'),
                ),
            ],
          );
        },
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: _c,
      builder: (context, _) {
        final media = MediaQuery.of(context);
        final wide = media.size.width >= 900;
        final pad = media.padding;
        final topInset = pad.top + _barHeight;
        final contentLeft = wide ? 12 + _sidebarWidth : 0.0;
        final sidebar = _Sidebar(
          controller: _c,
          scrollController: _sidebarScroll,
          onNewPlaylist: _newPlaylist,
          onRename: _renamePlaylist,
          onDelete: _deletePlaylist,
          onSelected: (id) async {
            await _c.selectPlaylist(id);
            _scaffold.currentState?.closeDrawer();
          },
        );
        final insets = _Insets(top: topInset, bottom: _bottomStack, safeBottom: pad.bottom);
        final content = _c.selectedPlaylistId == null
            ? _LibraryView(
                controller: _c,
                scrollController: _libraryScroll,
                insets: insets,
                selected: _selected,
                onToggle: (id) => setState(() => _selected.contains(id) ? _selected.remove(id) : _selected.add(id)),
              )
            : _PlaylistView(
                controller: _c,
                scrollController: _playlistScroll,
                insets: insets,
                onOpenTransition: _openTransition,
                onExport: _export,
                onRename: () {
                  final p = _c.detail?.info;
                  if (p != null) _renamePlaylist(p);
                },
              );
        return Scaffold(
          key: _scaffold,
          backgroundColor: DjxColors.background,
          drawer: wide
              ? null
              : Drawer(
                  width: 300,
                  child: Glass(
                    weight: GlassWeight.thick,
                    borderRadius: const BorderRadius.horizontal(right: Radius.circular(26)),
                    child: SafeArea(right: false, child: sidebar),
                  ),
                ),
          body: CallbackShortcuts(
            bindings: {const SingleActivator(LogicalKeyboardKey.space): _c.togglePlayback},
            child: Focus(
              autofocus: true,
              child: _NowPlayingTint(
                controller: _c,
                builder: (context, tint) => AmbientBackground(
                  tint: tint,
                  child: BackdropGroup(
                    child: Stack(
                      children: [
                        // Content runs edge to edge and scrolls under the floating glass.
                        Positioned(left: contentLeft, top: 0, right: 0, bottom: 0, child: content),
                        if (wide)
                          Positioned(
                            left: 12,
                            top: topInset + 6,
                            bottom: 12 + pad.bottom,
                            width: _sidebarWidth - 12,
                            child: Glass(
                              weight: GlassWeight.thick,
                              borderRadius: const BorderRadius.all(Radius.circular(22)),
                              child: sidebar,
                            ),
                          ),
                        Positioned(
                          left: 0,
                          right: 0,
                          top: 0,
                          child: _TopBar(
                            controller: _c,
                            topPadding: pad.top,
                            height: _barHeight,
                            showMenu: !wide,
                            onMenu: () => _scaffold.currentState?.openDrawer(),
                          ),
                        ),
                        Positioned(
                          left: contentLeft + 12,
                          right: 12,
                          bottom: 12 + pad.bottom,
                          child: _MeasureHeight(
                            onHeight: (h) => _bottomStack.value = h,
                            child: Column(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                _SelectionBar(
                                  controller: _c,
                                  count: _c.selectedPlaylistId == null ? _selected.length : 0,
                                  onAdd: _addSelectedTo,
                                  onClear: () => setState(_selected.clear),
                                ),
                                _NowPlayingBar(controller: _c),
                              ],
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Where the floating glass sits, so scrolling content can start below the top bar and end above
/// the bottom stack.
class _Insets {
  const _Insets({required this.top, required this.bottom, required this.safeBottom});
  final double top;
  final ValueListenable<double> bottom;
  final double safeBottom;

  EdgeInsets list(double bottomHeight, {double horizontal = 16}) =>
      EdgeInsets.fromLTRB(horizontal, 0, horizontal, bottomHeight + safeBottom + 36);
}

/// Reports its child's height after layout (for the floating bottom stack).
class _MeasureHeight extends SingleChildRenderObjectWidget {
  const _MeasureHeight({required this.onHeight, required super.child});
  final ValueChanged<double> onHeight;

  @override
  RenderObject createRenderObject(BuildContext context) => _RenderMeasureHeight(onHeight);

  @override
  void updateRenderObject(BuildContext context, _RenderMeasureHeight renderObject) => renderObject.onHeight = onHeight;
}

class _RenderMeasureHeight extends RenderProxyBox {
  _RenderMeasureHeight(this.onHeight);
  ValueChanged<double> onHeight;
  double? _last;

  @override
  void performLayout() {
    super.performLayout();
    final h = size.height;
    if (h != _last) {
      _last = h;
      WidgetsBinding.instance.addPostFrameCallback((_) => onHeight(h));
    }
  }
}

/// Glow colour for the ambient background: the playing track's artwork, else the open
/// playlist's first track, else the accent.
class _NowPlayingTint extends StatelessWidget {
  const _NowPlayingTint({required this.controller, required this.builder});
  final DjxController controller;
  final Widget Function(BuildContext context, Color? tint) builder;

  @override
  Widget build(BuildContext context) {
    return PlaybackSelect<int>(
      listenable: controller.playback,
      select: (s) => s == null || s.mode == djx.PlaybackMode.idle ? -1 : s.trackId,
      builder: (context, trackId) {
        var track = trackId >= 0 ? controller.trackById(trackId) : null;
        final d = controller.detail;
        if (track == null && controller.selectedPlaylistId != null && d != null && d.tracks.isNotEmpty) {
          track = d.tracks.first;
        }
        return ArtworkTintBuilder(path: track?.coverPath, seed: track?.title, builder: builder);
      },
    );
  }
}

// ------------------------------------------------------------------------------------------------

/// Edge-to-edge glass chrome; the list scrolls underneath it.
class _TopBar extends StatelessWidget {
  const _TopBar({
    required this.controller,
    required this.topPadding,
    required this.height,
    required this.showMenu,
    required this.onMenu,
  });
  final DjxController controller;
  final double topPadding;
  final double height;
  final bool showMenu;
  final VoidCallback onMenu;

  @override
  Widget build(BuildContext context) {
    final compact = MediaQuery.sizeOf(context).width < 600;
    return Glass(
      weight: GlassWeight.chrome,
      borderRadius: BorderRadius.zero,
      child: Container(
        height: height + topPadding,
        padding: EdgeInsets.fromLTRB(12, topPadding, 12, 0),
        child: Row(
          children: [
            if (showMenu) IconButton(onPressed: onMenu, icon: const Icon(Icons.menu_rounded), tooltip: 'Playlists'),
            const _Logo(),
            const SizedBox(width: 16),
            Expanded(child: _ImportStatus(controller: controller)),
            const SizedBox(width: 8),
            _ActionButton(
              icon: Icons.library_music_rounded,
              label: compact ? null : 'Add Audio Files',
              tooltip: 'Add audio files (MP3, OPUS, FLAC, AAC, M4A, WAV, OGG, ALAC, AIFF, WMA)',
              onTap: controller.pickAndImportFiles,
            ),
            const SizedBox(width: 8),
            _ActionButton(
              icon: Icons.create_new_folder_rounded,
              label: compact ? null : 'Add Folder',
              tooltip: 'Add a music folder (scanned recursively)',
              onTap: controller.pickAndImportFolder,
            ),
          ],
        ),
      ),
    );
  }
}

class _Logo extends StatelessWidget {
  const _Logo();

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Image.asset('assets/icon/djx_logo.png', width: 32, height: 32, filterQuality: FilterQuality.medium),
        const SizedBox(width: 10),
        const Text(
          'DJX',
          style: TextStyle(color: DjxColors.textPrimary, fontSize: 20, fontWeight: FontWeight.w900, letterSpacing: 1.2),
        ),
      ],
    );
  }
}

class _ImportStatus extends StatelessWidget {
  const _ImportStatus({required this.controller});
  final DjxController controller;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<ImportProgress?>(
      valueListenable: controller.importProgress,
      builder: (context, p, _) {
        if (p == null) return const SizedBox.shrink();
        final count = p.total > 0 ? ' ${p.done}/${p.total}' : '';
        return Column(
          mainAxisAlignment: MainAxisAlignment.center,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              '${p.phase}$count${p.message.isEmpty ? '' : ' · ${p.message}'}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: DjxText.meta,
            ),
            const SizedBox(height: 6),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 360),
              child: ClipRRect(
                borderRadius: BorderRadius.circular(2),
                child: LinearProgressIndicator(value: p.fraction, minHeight: 3),
              ),
            ),
          ],
        );
      },
    );
  }
}

class _ActionButton extends StatelessWidget {
  const _ActionButton({required this.icon, required this.onTap, this.label, this.tooltip, this.filled = false});
  final IconData icon;
  final String? label;
  final String? tooltip;
  final VoidCallback? onTap;
  final bool filled;

  @override
  Widget build(BuildContext context) {
    final fg = filled ? DjxColors.background : DjxColors.textPrimary;
    // A filled button without onTap is a decoration for a parent (e.g. a popup menu anchor).
    final disabled = onTap == null && !filled;
    // Translucent "vibrant" fill rather than blurred glass: these sit on the chrome or on the
    // header, and glass must not stack on glass.
    final button = Material(
      color: filled ? DjxColors.accent : (disabled ? const Color(0x0AFFFFFF) : DjxColors.glassFill),
      shape: StadiumBorder(side: BorderSide(color: filled ? const Color(0x33FFFFFF) : DjxColors.glassEdge)),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: EdgeInsets.symmetric(horizontal: label == null ? 10 : 14, vertical: 9),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(icon, size: 18, color: disabled ? DjxColors.textMuted : fg),
              if (label != null) ...[
                const SizedBox(width: 8),
                Text(
                  label!,
                  style: TextStyle(
                    color: disabled ? DjxColors.textMuted : fg,
                    fontSize: 13,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
    final pressable = Pressable(enabled: !disabled, child: button);
    return tooltip == null ? pressable : Tooltip(message: tooltip!, child: pressable);
  }
}

// ------------------------------------------------------------------------------------------------

class _Sidebar extends StatelessWidget {
  const _Sidebar({
    required this.controller,
    required this.scrollController,
    required this.onNewPlaylist,
    required this.onRename,
    required this.onDelete,
    required this.onSelected,
  });

  final DjxController controller;
  final ScrollController scrollController;
  final VoidCallback onNewPlaylist;
  final ValueChanged<djx.PlaylistInfo> onRename;
  final ValueChanged<djx.PlaylistInfo> onDelete;
  final ValueChanged<int?> onSelected;

  @override
  Widget build(BuildContext context) {
    final selected = controller.selectedPlaylistId;
    return ListView(
      controller: scrollController,
      padding: const EdgeInsets.symmetric(vertical: 12, horizontal: 10),
      children: [
        _SidebarTile(
          icon: Icons.album_rounded,
          title: 'All tracks',
          subtitle: '${controller.tracks.length} in library',
          selected: selected == null,
          onTap: () => onSelected(null),
        ),
        const SizedBox(height: 18),
        Row(
          children: [
            Padding(
              padding: const EdgeInsets.only(left: 8),
              child: Text('PLAYLISTS', style: DjxText.vibrant(11, color: DjxColors.textSecondary)),
            ),
            const Spacer(),
            IconButton(onPressed: onNewPlaylist, icon: const Icon(Icons.add_rounded), tooltip: 'New playlist'),
          ],
        ),
        if (controller.playlists.isEmpty)
          const Padding(
            padding: EdgeInsets.all(8),
            child: Text('Create a playlist, add tracks, then turn on Mix.', style: DjxText.subtitle),
          ),
        for (final p in controller.playlists)
          _SidebarTile(
            icon: Icons.queue_music_rounded,
            leading: PlaylistArtwork(info: p, size: 38, radius: 8),
            title: p.name,
            subtitle: '${p.trackCount} track${p.trackCount == 1 ? '' : 's'}${p.mixEnabled ? ' · Mix' : ''}',
            selected: selected == p.id,
            onTap: () => onSelected(p.id),
            trailing: PopupMenuButton<String>(
              tooltip: 'Playlist options',
              icon: const Icon(Icons.more_horiz_rounded, size: 18, color: DjxColors.textSecondary),
              onSelected: (v) => v == 'rename' ? onRename(p) : onDelete(p),
              itemBuilder: (_) => const [
                PopupMenuItem(value: 'rename', child: Text('Rename')),
                PopupMenuItem(value: 'delete', child: Text('Delete')),
              ],
            ),
          ),
      ],
    );
  }
}

class _SidebarTile extends StatelessWidget {
  const _SidebarTile({
    required this.icon,
    required this.title,
    required this.subtitle,
    required this.selected,
    required this.onTap,
    this.trailing,
    this.leading,
  });

  final IconData icon;
  final Widget? leading;
  final String title;
  final String subtitle;
  final bool selected;
  final VoidCallback onTap;
  final Widget? trailing;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Material(
        color: selected ? DjxColors.glassFillStrong : Colors.transparent,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(12),
          side: BorderSide(color: selected ? DjxColors.glassEdge : Colors.transparent),
        ),
        child: InkWell(
          borderRadius: BorderRadius.circular(12),
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(10, 8, 4, 8),
            child: Row(
              children: [
                leading ??
                    Container(
                      width: 38,
                      height: 38,
                      decoration: BoxDecoration(
                        color: selected ? DjxColors.accentDim : DjxColors.glassFill,
                        borderRadius: BorderRadius.circular(9),
                      ),
                      child: Icon(icon, size: 20, color: selected ? DjxColors.accent : DjxColors.textSecondary),
                    ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: DjxText.vibrant(14, weight: selected ? FontWeight.w700 : FontWeight.w600),
                      ),
                      Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis, style: DjxText.meta),
                    ],
                  ),
                ),
                ?trailing,
              ],
            ),
          ),
        ),
      ),
    );
  }
}

// ------------------------------------------------------------------------------------------------

String _formatLong(double secs) {
  final total = secs.round();
  final h = total ~/ 3600;
  final m = (total % 3600) ~/ 60;
  return h > 0 ? '$h h $m min' : '$m min';
}

class _PlaylistView extends StatelessWidget {
  const _PlaylistView({
    required this.controller,
    required this.scrollController,
    required this.insets,
    required this.onOpenTransition,
    required this.onExport,
    required this.onRename,
  });

  final DjxController controller;
  final ScrollController scrollController;
  final _Insets insets;
  final ValueChanged<int> onOpenTransition;
  final VoidCallback onExport;
  final VoidCallback onRename;

  @override
  Widget build(BuildContext context) {
    final d = controller.detail;
    if (d == null) return const Center(child: CircularProgressIndicator());
    return ValueListenableBuilder<double>(
      valueListenable: insets.bottom,
      builder: (context, bottom, _) => _list(context, d, insets.list(bottom)),
    );
  }

  Widget _list(BuildContext context, djx.PlaylistDetail d, EdgeInsets padding) {
    final tracks = d.tracks;
    final mix = d.info.mixEnabled;
    // Only (here?, playing, current track, current transition) matter to the list; the ~60 Hz
    // position reports never rebuild it.
    return PlaybackSelect<(bool, bool, int, int)>(
      listenable: controller.playback,
      select: (s) {
        final here = s != null && s.mode == djx.PlaybackMode.playlist && s.playlistId == d.info.id;
        return (here, here && s.playing, here ? s.trackId : -1, here ? s.transitionIndex : -1);
      },
      builder: (context, sel) {
        final (_, playing, currentTrack, currentTransition) = sel;
        return ReorderableListView.builder(
          scrollController: scrollController,
          padding: padding,
          buildDefaultDragHandles: false,
          // Lifted rows become a small glass card while dragging.
          proxyDecorator: (child, index, animation) => AnimatedBuilder(
            animation: animation,
            builder: (context, child) => Transform.scale(
              scale: 1 + 0.02 * Curves.easeOut.transform(animation.value),
              child: Glass(
                weight: GlassWeight.thin,
                borderRadius: const BorderRadius.all(Radius.circular(14)),
                child: child!,
              ),
            ),
            child: child,
          ),
          header: _PlaylistHeader(
            topInset: insets.top,
            controller: controller,
            detail: d,
            playing: playing,
            onExport: onExport,
            onRename: onRename,
          ),
          itemCount: tracks.length,
          onReorderItem: (from, to) => controller.move(from, to),
          itemBuilder: (context, i) {
            final t = tracks[i];
            final summary = i < d.transitions.length ? d.transitions[i] : null;
            return KeyedSubtree(
              key: ValueKey('track-${t.id}'),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  _PlaylistTrackRow(
                    index: i,
                    track: t,
                    trim: i < d.trims.length
                        ? d.trims[i]
                        : djx.TrimRange(trimmed: false, startSecs: 0, endSecs: t.durationSecs),
                    mix: mix,
                    current: currentTrack == t.id,
                    onPlay: () => controller.playMix(startIndex: i),
                    onRemove: () => controller.removeAt(i),
                    onReanalyze: () => controller.reanalyze(t.id),
                    onTrim: () => TrimDialog.show(
                      context,
                      controller,
                      t,
                      i < d.trims.length
                          ? d.trims[i]
                          : djx.TrimRange(trimmed: false, startSecs: 0, endSecs: t.durationSecs),
                    ),
                  ),
                  if (mix && summary != null && i < tracks.length - 1)
                    TransitionBadge(
                      bars: summary.bars,
                      preset: summary.preset,
                      beatmatched: summary.beatmatched,
                      keyScore: summary.keyScore,
                      active: currentTransition == i,
                      onTap: () => onOpenTransition(i),
                    ),
                ],
              ),
            );
          },
        );
      },
    );
  }
}

class _PlaylistHeader extends StatelessWidget {
  const _PlaylistHeader({
    required this.topInset,
    required this.controller,
    required this.detail,
    required this.playing,
    required this.onExport,
    required this.onRename,
  });

  final double topInset;
  final DjxController controller;
  final djx.PlaylistDetail detail;
  final bool playing;
  final VoidCallback onExport;
  final VoidCallback onRename;

  @override
  Widget build(BuildContext context) {
    final d = detail;
    final compact = MediaQuery.sizeOf(context).width < 600;
    final hasTracks = d.tracks.isNotEmpty;
    final pending = d.tracks.where((t) => t.analysis == djx.AnalysisState.pending).length;
    return Padding(
      padding: EdgeInsets.only(top: topInset + 24, bottom: 12, left: 4, right: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              _HeaderArtwork(controller: controller, info: d.info, size: compact ? 96 : 140),
              const SizedBox(width: 20),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      d.info.mixEnabled ? 'PLAYLIST · MIX' : 'PLAYLIST',
                      style: DjxText.vibrant(11, color: DjxColors.textSecondary).copyWith(letterSpacing: 1.4),
                    ),
                    const SizedBox(height: 4),
                    GestureDetector(
                      onTap: onRename,
                      child: Text(
                        d.info.name,
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: DjxText.heading.copyWith(
                          fontSize: compact ? 24 : 36,
                          height: 1.05,
                          letterSpacing: compact ? -0.5 : -0.9,
                        ),
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      '${d.tracks.length} track${d.tracks.length == 1 ? '' : 's'} · ${_formatLong(d.mixDurationSecs)}'
                      '${d.info.mixEnabled ? ' mix' : ''}'
                      '${pending > 0 ? ' · analysing $pending' : ''}',
                      style: DjxText.vibrant(13, color: DjxColors.textSecondary, weight: FontWeight.w500),
                    ),
                  ],
                ),
              ),
            ],
          ),
          const SizedBox(height: 18),
          Wrap(
            spacing: 10,
            runSpacing: 10,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              _PlayButton(
                playing: playing,
                enabled: hasTracks,
                onTap: () => playing || controller.isPlayingPlaylist(d.info.id)
                    ? controller.togglePlayback()
                    : controller.playMix(),
              ),
              _MixToggle(enabled: d.info.mixEnabled, onChanged: controller.setMixEnabled),
              _ActionButton(
                icon: Icons.auto_awesome_rounded,
                label: 'Smart Reorder',
                tooltip: 'Re-sequence by Camelot key and tempo',
                onTap: d.tracks.length > 2 ? controller.smartReorder : null,
              ),
              if (d.info.canUndoReorder)
                _ActionButton(icon: Icons.undo_rounded, label: 'Undo', onTap: controller.undoReorder),
              _ActionButton(
                icon: Icons.ios_share_rounded,
                label: 'Export Mix',
                tooltip: 'Render to 24-bit WAV or FLAC with a .cue sheet',
                onTap: hasTracks ? onExport : null,
              ),
            ],
          ),
          if (!hasTracks) ...[
            const SizedBox(height: 40),
            const Center(
              child: Text(
                'This playlist is empty.\nUse Add Audio Files / Add Folder, or add tracks from All tracks.',
                textAlign: TextAlign.center,
                style: DjxText.subtitle,
              ),
            ),
          ],
          const SizedBox(height: 8),
        ],
      ),
    );
  }
}

/// Playlist artwork in the header; click it to choose a custom image or go back to the mosaic.
class _HeaderArtwork extends StatefulWidget {
  const _HeaderArtwork({required this.controller, required this.info, required this.size});
  final DjxController controller;
  final djx.PlaylistInfo info;
  final double size;

  @override
  State<_HeaderArtwork> createState() => _HeaderArtworkState();
}

class _HeaderArtworkState extends State<_HeaderArtwork> {
  bool _hover = false;

  @override
  Widget build(BuildContext context) {
    final custom = widget.info.coverPath != null;
    return PopupMenuButton<String>(
      tooltip: 'Change artwork',
      position: PopupMenuPosition.under,
      onSelected: (v) =>
          v == 'change' ? widget.controller.changePlaylistCover() : widget.controller.resetPlaylistCover(),
      itemBuilder: (_) => [
        const PopupMenuItem(value: 'change', child: Text('Choose image…')),
        PopupMenuItem(value: 'reset', enabled: custom, child: const Text('Use song covers')),
      ],
      child: MouseRegion(
        onEnter: (_) => setState(() => _hover = true),
        onExit: (_) => setState(() => _hover = false),
        child: Stack(
          children: [
            DecoratedBox(
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(12),
                boxShadow: const [
                  BoxShadow(color: Color(0x80000000), blurRadius: 30, spreadRadius: -6, offset: Offset(0, 14)),
                ],
              ),
              child: PlaylistArtwork(info: widget.info, size: widget.size),
            ),
            Positioned.fill(
              child: AnimatedOpacity(
                duration: const Duration(milliseconds: 150),
                opacity: _hover ? 1 : 0,
                child: DecoratedBox(
                  decoration: BoxDecoration(color: const Color(0x8C000000), borderRadius: BorderRadius.circular(10)),
                  child: const Center(child: Icon(Icons.edit_rounded, color: DjxColors.textPrimary)),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _PlayButton extends StatelessWidget {
  const _PlayButton({required this.playing, required this.enabled, required this.onTap});
  final bool playing;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: playing ? 'Pause' : 'Play mix',
      child: Pressable(
        enabled: enabled,
        scale: 0.94,
        child: DecoratedBox(
          decoration: BoxDecoration(
            shape: BoxShape.circle,
            boxShadow: enabled
                ? const [BoxShadow(color: Color(0x5522C55E), blurRadius: 22, spreadRadius: -2, offset: Offset(0, 6))]
                : null,
          ),
          child: Material(
            color: enabled ? DjxColors.accent : DjxColors.glassFill,
            shape: const CircleBorder(),
            clipBehavior: Clip.antiAlias,
            child: InkWell(
              onTap: enabled ? onTap : null,
              child: SizedBox.square(
                dimension: 52,
                child: PlayPauseGlyph(playing: playing, size: 32, color: DjxColors.background),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The "Mix" pill: shows BPM, keys and transition badges, and plays with transitions.
class _MixToggle extends StatelessWidget {
  const _MixToggle({required this.enabled, required this.onChanged});
  final bool enabled;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      toggled: enabled,
      label: 'Mix',
      child: Tooltip(
        message: enabled ? 'Mix on: beat-matched transitions' : 'Mix off: play tracks back to back',
        child: Pressable(
          child: Material(
            color: enabled ? DjxColors.textPrimary : DjxColors.glassFill,
            shape: StadiumBorder(side: BorderSide(color: enabled ? DjxColors.textPrimary : DjxColors.glassEdge)),
            clipBehavior: Clip.antiAlias,
            child: InkWell(
              onTap: () => onChanged(!enabled),
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(
                      Icons.shuffle_on_rounded,
                      size: 18,
                      color: enabled ? DjxColors.background : DjxColors.textPrimary,
                    ),
                    const SizedBox(width: 8),
                    Text(
                      'Mix',
                      style: TextStyle(
                        color: enabled ? DjxColors.background : DjxColors.textPrimary,
                        fontSize: 13,
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _AnalysisIndicator extends StatelessWidget {
  const _AnalysisIndicator({required this.track, required this.onRetry});
  final djx.TrackInfo track;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    switch (track.analysis) {
      case djx.AnalysisState.ready:
        return const SizedBox.shrink();
      case djx.AnalysisState.pending:
        return const Tooltip(
          message: 'Analysing beat grid, key and waveform',
          child: SizedBox.square(dimension: 14, child: CircularProgressIndicator(strokeWidth: 2)),
        );
      case djx.AnalysisState.failed:
        return Tooltip(
          message: 'Analysis failed: ${track.analysisError ?? 'unknown error'}\nTap to retry',
          child: InkWell(
            onTap: onRetry,
            child: const Icon(Icons.error_outline_rounded, size: 18, color: DjxColors.danger),
          ),
        );
    }
  }
}

class _PlaylistTrackRow extends StatelessWidget {
  const _PlaylistTrackRow({
    required this.index,
    required this.track,
    required this.trim,
    required this.onTrim,
    required this.mix,
    required this.current,
    required this.onPlay,
    required this.onRemove,
    required this.onReanalyze,
  });

  final int index;
  final djx.TrackInfo track;
  final djx.TrimRange trim;
  final VoidCallback onTrim;
  final bool mix;
  final bool current;
  final VoidCallback onPlay;
  final VoidCallback onRemove;
  final VoidCallback onReanalyze;

  @override
  Widget build(BuildContext context) {
    final compact = MediaQuery.sizeOf(context).width < 600;
    final ready = track.analysis == djx.AnalysisState.ready;
    return Material(
      color: current ? DjxColors.glassFillStrong : Colors.transparent,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: current ? DjxColors.glassEdge : Colors.transparent),
      ),
      child: InkWell(
        borderRadius: BorderRadius.circular(14),
        onDoubleTap: onPlay,
        onTap: compact ? onPlay : null,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
          child: Row(
            children: [
              SizedBox(
                width: 22,
                child: current
                    ? const Icon(Icons.graphic_eq_rounded, size: 16, color: DjxColors.accent)
                    : Text('${index + 1}', textAlign: TextAlign.center, style: DjxText.meta),
              ),
              const SizedBox(width: 10),
              CoverArt(path: track.coverPath, size: 44, seed: track.title),
              const SizedBox(width: 12),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      track.title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: DjxText.vibrant(
                        15,
                        color: current ? DjxColors.accent : DjxColors.textPrimary,
                        weight: FontWeight.w600,
                      ),
                    ),
                    Text(
                      track.artist.isEmpty ? 'Unknown artist' : track.artist,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: DjxText.subtitle,
                    ),
                  ],
                ),
              ),
              _AnalysisIndicator(track: track, onRetry: onReanalyze),
              if (mix && ready) ...[
                const SizedBox(width: 10),
                Text(formatBpm(track.bpm), style: DjxText.meta),
                const SizedBox(width: 8),
                CamelotBadge(track.camelot, compact: compact),
              ],
              if (trim.trimmed) ...[
                const SizedBox(width: 12),
                Tooltip(
                  message:
                      'Plays ${formatClock(trim.startSecs)}–${formatClock(trim.endSecs)} of ${formatClock(track.durationSecs)}',
                  child: InkWell(
                    onTap: onTrim,
                    borderRadius: BorderRadius.circular(6),
                    child: const Padding(
                      padding: EdgeInsets.all(2),
                      child: Icon(Icons.content_cut_rounded, size: 15, color: DjxColors.accent),
                    ),
                  ),
                ),
              ],
              if (!compact || trim.trimmed) ...[
                const SizedBox(width: 8),
                SizedBox(
                  width: 40,
                  child: Text(
                    formatClock(trim.trimmed ? trim.endSecs - trim.startSecs : track.durationSecs),
                    textAlign: TextAlign.right,
                    style: DjxText.meta.copyWith(color: trim.trimmed ? DjxColors.accent : null),
                  ),
                ),
              ],
              PopupMenuButton<String>(
                tooltip: 'Track options',
                icon: const Icon(Icons.more_horiz_rounded, size: 18, color: DjxColors.textSecondary),
                onSelected: (v) {
                  switch (v) {
                    case 'play':
                      onPlay();
                    case 'remove':
                      onRemove();
                    case 'analyze':
                      onReanalyze();
                    case 'trim':
                      onTrim();
                  }
                },
                itemBuilder: (_) => [
                  const PopupMenuItem(value: 'play', child: Text('Play mix from here')),
                  PopupMenuItem(
                    value: 'trim',
                    enabled: track.analysis == djx.AnalysisState.ready,
                    child: Text(trim.trimmed ? 'Edit trim…' : 'Trim…'),
                  ),
                  const PopupMenuItem(value: 'analyze', child: Text('Re-analyse')),
                  const PopupMenuItem(value: 'remove', child: Text('Remove from playlist')),
                ],
              ),
              ReorderableDragStartListener(
                index: index,
                child: const Padding(
                  padding: EdgeInsets.all(4),
                  child: Icon(Icons.drag_indicator_rounded, size: 20, color: DjxColors.textMuted),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

// ------------------------------------------------------------------------------------------------

class _LibraryView extends StatelessWidget {
  const _LibraryView({
    required this.controller,
    required this.scrollController,
    required this.insets,
    required this.selected,
    required this.onToggle,
  });

  final DjxController controller;
  final ScrollController scrollController;
  final _Insets insets;
  final Set<int> selected;
  final ValueChanged<int> onToggle;

  @override
  Widget build(BuildContext context) {
    final tracks = controller.tracks;
    return ValueListenableBuilder<double>(
      valueListenable: insets.bottom,
      builder: (context, bottom, _) => CustomScrollView(
        controller: scrollController,
        slivers: [
          SliverPadding(
            padding: EdgeInsets.fromLTRB(20, insets.top + 24, 20, 12),
            sliver: SliverToBoxAdapter(
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.baseline,
                textBaseline: TextBaseline.alphabetic,
                children: [
                  Text('All tracks', style: DjxText.heading.copyWith(fontSize: 30, letterSpacing: -0.8)),
                  const SizedBox(width: 12),
                  if (tracks.isNotEmpty)
                    Text(
                      '${tracks.length} track${tracks.length == 1 ? '' : 's'}',
                      style: DjxText.vibrant(13, color: DjxColors.textSecondary, weight: FontWeight.w500),
                    ),
                ],
              ),
            ),
          ),
          if (tracks.isEmpty)
            const SliverFillRemaining(
              hasScrollBody: false,
              child: Center(
                child: Text(
                  'Your library is empty.\nAdd audio files or a music folder to get started.',
                  textAlign: TextAlign.center,
                  style: DjxText.subtitle,
                ),
              ),
            )
          else
            SliverPadding(
              padding: insets.list(bottom),
              sliver: SliverFixedExtentList(
                itemExtent: 92,
                delegate: SliverChildBuilderDelegate(childCount: tracks.length, (context, i) {
                  final t = tracks[i];
                  final isSelected = selected.contains(t.id);
                  final ready = t.analysis == djx.AnalysisState.ready;
                  // BPM · key · format · duration, under the title.
                  final meta = [
                    if (ready) formatBpm(t.bpm).replaceAll('bpm', 'BPM'),
                    if (ready && t.camelot.isNotEmpty) t.camelot,
                    if (t.codec.isNotEmpty) t.codec,
                    formatClock(t.durationSecs),
                  ];
                  return Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Material(
                      color: isSelected ? const Color(0x1A22C55E) : Colors.transparent,
                      shape: RoundedRectangleBorder(
                        borderRadius: BorderRadius.circular(14),
                        side: BorderSide(color: isSelected ? const Color(0x5922C55E) : Colors.transparent),
                      ),
                      child: InkWell(
                        borderRadius: BorderRadius.circular(14),
                        onTap: () => onToggle(t.id),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                          child: Row(
                            children: [
                              Checkbox(
                                value: isSelected,
                                onChanged: (_) => onToggle(t.id),
                                activeColor: DjxColors.accent,
                                checkColor: DjxColors.background,
                              ),
                              const SizedBox(width: 4),
                              CoverArt(path: t.coverPath, size: 56, radius: 10, seed: t.title),
                              const SizedBox(width: 16),
                              Expanded(
                                child: Column(
                                  mainAxisAlignment: MainAxisAlignment.center,
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Text(
                                      t.title,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: DjxText.vibrant(15, weight: FontWeight.w600),
                                    ),
                                    const SizedBox(height: 2),
                                    Text(
                                      [
                                        t.artist.isEmpty ? 'Unknown artist' : t.artist,
                                        if (t.album.isNotEmpty) t.album,
                                      ].join(' · '),
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: DjxText.subtitle,
                                    ),
                                    const SizedBox(height: 3),
                                    Row(
                                      children: [
                                        if (ready && t.camelot.isNotEmpty) ...[
                                          CamelotBadge(t.camelot, compact: true),
                                          const SizedBox(width: 8),
                                        ],
                                        Flexible(
                                          child: Text(
                                            (ready ? meta.where((m) => m != t.camelot) : ['Analysing…', ...meta]).join(
                                              '  ·  ',
                                            ),
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                            style: DjxText.meta.copyWith(color: DjxColors.textMuted, fontSize: 11.5),
                                          ),
                                        ),
                                      ],
                                    ),
                                  ],
                                ),
                              ),
                              const SizedBox(width: 8),
                              _AnalysisIndicator(track: t, onRetry: () => controller.reanalyze(t.id)),
                              PopupMenuButton<String>(
                                tooltip: 'Track options',
                                icon: const Icon(Icons.more_horiz_rounded, size: 18, color: DjxColors.textSecondary),
                                onSelected: (v) async {
                                  if (v == 'analyze') {
                                    await controller.reanalyze(t.id);
                                  } else if (v == 'delete') {
                                    await controller.removeFromLibrary(t.id);
                                  } else if (v.startsWith('add:')) {
                                    await controller.addToPlaylist(int.parse(v.substring(4)), [t.id]);
                                    controller.toast('Added "${t.title}"');
                                  }
                                },
                                itemBuilder: (_) => [
                                  for (final p in controller.playlists)
                                    PopupMenuItem(value: 'add:${p.id}', child: Text('Add to ${p.name}')),
                                  const PopupMenuItem(value: 'analyze', child: Text('Re-analyse')),
                                  const PopupMenuItem(value: 'delete', child: Text('Remove from library')),
                                ],
                              ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  );
                }),
              ),
            ),
        ],
      ),
    );
  }
}

/// Floating glass bar for a multi-selection in All tracks (stays reachable however far the list
/// is scrolled). Materializes from the bottom edge and leaves the same way.
class _SelectionBar extends StatelessWidget {
  const _SelectionBar({required this.controller, required this.count, required this.onAdd, required this.onClear});
  final DjxController controller;
  final int count;

  /// `null` means "new playlist".
  final ValueChanged<int?> onAdd;
  final VoidCallback onClear;

  @override
  Widget build(BuildContext context) {
    final Widget bar = count == 0
        ? const SizedBox(width: double.infinity, key: ValueKey('none'))
        : Padding(
            key: const ValueKey('bar'),
            padding: const EdgeInsets.only(bottom: 10),
            child: Center(
              child: Glass(
                weight: GlassWeight.regular,
                borderRadius: const BorderRadius.all(Radius.circular(999)),
                padding: const EdgeInsets.fromLTRB(18, 6, 6, 6),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text('$count selected', style: DjxText.vibrant(13)),
                    const SizedBox(width: 14),
                    PopupMenuButton<int>(
                      tooltip: 'Add to playlist',
                      position: PopupMenuPosition.over,
                      // A null menu value reads as "dismissed", so "new playlist" uses -1.
                      onSelected: (id) => onAdd(id < 0 ? null : id),
                      itemBuilder: (_) => [
                        for (final p in controller.playlists) PopupMenuItem<int>(value: p.id, child: Text(p.name)),
                        const PopupMenuItem<int>(value: -1, child: Text('New playlist…')),
                      ],
                      child: const _ActionButton(
                        icon: Icons.playlist_add_rounded,
                        label: 'Add to playlist',
                        onTap: null,
                        filled: true,
                      ),
                    ),
                    IconButton(onPressed: onClear, icon: const Icon(Icons.close_rounded), tooltip: 'Clear selection'),
                  ],
                ),
              ),
            ),
          );
    return _MaterializeSwitcher(child: bar);
  }
}

/// Enter and exit along the same path: up from the bottom edge with scale + fade, so glass reads
/// as a material arriving rather than a plain opacity change. Reduced motion: fade only.
class _MaterializeSwitcher extends StatelessWidget {
  const _MaterializeSwitcher({required this.child});
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final reduce = MediaQuery.disableAnimationsOf(context);
    return AnimatedSize(
      duration: Duration(milliseconds: reduce ? 0 : 280),
      curve: Curves.easeOutCubic,
      alignment: Alignment.bottomCenter,
      child: AnimatedSwitcher(
        duration: const Duration(milliseconds: 240),
        reverseDuration: const Duration(milliseconds: 180),
        switchInCurve: Curves.easeOutCubic,
        switchOutCurve: Curves.easeInCubic,
        transitionBuilder: (child, anim) {
          if (reduce) return FadeTransition(opacity: anim, child: child);
          return FadeTransition(
            opacity: anim,
            child: SlideTransition(
              position: Tween(begin: const Offset(0, 0.35), end: Offset.zero).animate(anim),
              child: ScaleTransition(scale: Tween(begin: 0.94, end: 1.0).animate(anim), child: child),
            ),
          );
        },
        child: child,
      ),
    );
  }
}

// ------------------------------------------------------------------------------------------------

class _NowPlayingBar extends StatelessWidget {
  const _NowPlayingBar({required this.controller});
  final DjxController controller;

  @override
  Widget build(BuildContext context) {
    return PlaybackSelect<(bool, int, int, bool, bool, double)>(
      listenable: controller.playback,
      select: (s) {
        if (s == null || s.mode != djx.PlaybackMode.playlist) return (false, -1, -1, false, false, 0.0);
        return (true, s.trackId, s.transitionIndex, s.playing, s.buffering, s.mixDurationSecs);
      },
      builder: (context, sel) {
        final (visible, trackId, transition, playing, buffering, duration) = sel;
        final Widget bar = !visible
            ? const SizedBox(width: double.infinity, key: ValueKey('hidden'))
            : _NowPlayingContent(
                key: const ValueKey('bar'),
                controller: controller,
                track: controller.trackById(trackId),
                transition: transition,
                playing: playing,
                buffering: buffering,
                duration: duration,
              );
        return _MaterializeSwitcher(child: bar);
      },
    );
  }
}

class _NowPlayingContent extends StatelessWidget {
  const _NowPlayingContent({
    super.key,
    required this.controller,
    required this.track,
    required this.transition,
    required this.playing,
    required this.buffering,
    required this.duration,
  });

  final DjxController controller;
  final djx.TrackInfo? track;
  final int transition;
  final bool playing;
  final bool buffering;
  final double duration;

  @override
  Widget build(BuildContext context) {
    final mixing = transition >= 0;
    return Glass(
      weight: GlassWeight.regular,
      borderRadius: const BorderRadius.all(Radius.circular(22)),
      padding: const EdgeInsets.fromLTRB(12, 10, 10, 8),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              AnimatedSwitcher(
                duration: const Duration(milliseconds: 250),
                child: CoverArt(
                  key: ValueKey(track?.id),
                  path: track?.coverPath,
                  size: 46,
                  radius: 10,
                  seed: track?.title ?? '',
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: AnimatedSwitcher(
                  duration: const Duration(milliseconds: 250),
                  layoutBuilder: (current, previous) =>
                      Stack(alignment: Alignment.centerLeft, children: [...previous, ?current]),
                  child: Column(
                    key: ValueKey((track?.id, mixing)),
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(
                        track?.title ?? '—',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: DjxText.vibrant(15, weight: FontWeight.w700),
                      ),
                      const SizedBox(height: 1),
                      Text(
                        mixing ? 'Mixing · transition ${transition + 1}' : (track?.artist ?? ''),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: DjxText.vibrant(
                          13,
                          color: mixing ? DjxColors.accent : DjxColors.textSecondary,
                          weight: FontWeight.w500,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
              if (buffering)
                const Padding(
                  padding: EdgeInsets.only(right: 12),
                  child: SizedBox.square(dimension: 16, child: CircularProgressIndicator(strokeWidth: 2)),
                ),
              IconButton(
                onPressed: controller.togglePlayback,
                icon: PlayPauseGlyph(playing: playing, size: 36, color: DjxColors.textPrimary, filledCircle: true),
                tooltip: playing ? 'Pause' : 'Play',
              ),
              IconButton(onPressed: controller.stopPlayback, icon: const Icon(Icons.stop_rounded), tooltip: 'Stop'),
            ],
          ),
          const SizedBox(height: 4),
          SmoothMixProgress(
            clock: controller.clock,
            playback: controller.playback,
            duration: duration <= 0 ? 1.0 : duration,
            onSeek: controller.seekMix,
          ),
        ],
      ),
    );
  }
}
