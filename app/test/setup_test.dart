// The first-run setup page offers OpenAI and a Ymir link, and is shown only when
// there is no link and no OpenAI connection. Uses a real unlinked core (not the
// demo node).
//
//   BRAGI_BRIDGE_LIB=$CARGO_TARGET_DIR/debug/libbragi_bridge.so flutter test test/setup_test.dart
import 'dart:io';

import 'package:bragi/src/api.dart';
import 'package:bragi/src/app.dart';
import 'package:bragi/src/controller.dart';
import 'package:bragi/src/rust/api/bragi.dart' as rust;
import 'package:bragi/src/rust/frb_generated.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  late Directory dir;

  setUpAll(() async {
    final lib = Platform.environment['BRAGI_BRIDGE_LIB'];
    await RustLib.init(
      externalLibrary: lib == null ? null : ExternalLibrary.open(lib),
    );
    dir = Directory.systemTemp.createTempSync('bragi-setup-test-');
  });

  tearDownAll(() async {
    await rust.shutdown();
    dir.deleteSync(recursive: true);
  });

  testWidgets(
    'setup page offers OpenAI and Ymir, and hides once an endpoint is saved',
    (tester) async {
      tester.view.physicalSize = const Size(900, 2200);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.runAsync(
        () => rust.start(dir: dir.path, label: 'Bragi setup test'),
      );
      final c = BragiController(const RustBragiApi());
      await tester.runAsync(c.attach);
      await tester.pumpWidget(BragiApp(controller: c));

      Future<void> until(String what, bool Function() done) async {
        for (var i = 0; i < 200; i++) {
          if (done()) return;
          await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 50)),
          );
          await tester.pump();
        }
        fail('timed out waiting for $what');
      }

      bool shown(String key) => find.byKey(Key(key)).evaluate().isNotEmpty;

      expect(c.linked, isFalse);
      expect(c.hasOpenAI, isFalse);
      expect(c.readyToChat, isFalse);

      await until(
        'the setup page',
        () => shown('connect-openai') && shown('show-code'),
      );
      expect(find.text('Connect Bragi'), findsOneWidget);
      expect(find.text('Connect OpenAI'), findsOneWidget);
      expect(find.text('Link Ymir'), findsOneWidget);

      await tester.tap(find.byKey(const Key('connect-openai')));
      await tester.pumpAndSettle();
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('ep-name')))
            .controller!
            .text,
        'OpenAI',
      );
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('ep-url')))
            .controller!
            .text,
        'https://api.openai.com/v1',
      );

      await tester.enterText(find.byKey(const Key('ep-key')), 'sk-test-setup');
      await tester.enterText(find.byKey(const Key('ep-model')), 'gpt-4o');
      await tester.tap(find.byKey(const Key('ep-save')));
      await tester.pump();
      await until(
        'chat after OpenAI is saved',
        () => c.readyToChat && shown('new-chat'),
      );

      expect(c.linked, isFalse);
      expect(c.hasOpenAI, isTrue);
      expect(shown('connect-openai'), isFalse);
      expect(shown('show-code'), isFalse);
    },
  );
}
