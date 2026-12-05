# デスクトップ通知

macOS の UNUserNotificationCenter は app bundle を必須とするため、署名の無い CLI デーモンは自アプリ名義の通知を出せません。
現実的な手段は、次の 3 つのいずれかです。

* osascript による簡易通知 (送信元は Script Editor に帰属します)
* terminal-notifier や alerter の同梱
* 最小の app bundle の生成

Linux では、notify-rust (D-Bus) で問題なく通知できます。

* https://developer.apple.com/forums/thread/724249
* https://github.com/hoodie/notify-rust

2026-09-19 に macOS 27 で、最小の app bundle による方法を検証しました ([実機検証の記録](verification-2026-09.md))。
ad hoc 署名した app bundle の実行ファイルを直接起動すると、UNUserNotificationCenter を取得し、通知の許可状態を取得できました。
bundle に入れない実行ファイルは、例外で異常終了しました。
jiyu はこの結果に基づき、`jiyu init` で最小の app bundle を生成し、デーモンをその実行ファイルとして動かします ([ADR 0019](../adr/0019-macos-app-bundle.md))。
