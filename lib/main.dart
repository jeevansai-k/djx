import 'package:material_ui/material_ui.dart';

import 'screens/library_playlist_screen.dart';
import 'src/rust/frb_generated.dart';
import 'state/media_session.dart';
import 'state/djx_controller.dart';
import 'theme/djx_theme.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  final controller = DjxController();
  runApp(DjxApp(controller: controller));
  await controller.init();
  // OS media controls (Android notification / lock screen, Bluetooth and headset buttons).
  try {
    await DjxAudioHandler.start(controller);
  } catch (e) {
    controller.toast('Media controls unavailable: $e');
  }
}

class DjxApp extends StatelessWidget {
  const DjxApp({super.key, required this.controller});
  final DjxController controller;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'DJX',
      debugShowCheckedModeBanner: false,
      theme: buildDjxTheme(),
      darkTheme: buildDjxTheme(),
      themeMode: ThemeMode.dark,
      home: AnimatedBuilder(
        animation: controller,
        builder: (context, _) {
          if (!controller.ready) {
            return const Scaffold(body: Center(child: CircularProgressIndicator()));
          }
          if (controller.fatalError != null) {
            return Scaffold(
              body: Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Text(
                    'DJX could not start:\n${controller.fatalError}',
                    textAlign: TextAlign.center,
                    style: DjxText.subtitle,
                  ),
                ),
              ),
            );
          }
          return LibraryPlaylistScreen(controller: controller);
        },
      ),
    );
  }
}
