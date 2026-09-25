# デスクトップ通知

macOS は UNUserNotificationCenter が app bundle 必須で、署名なし CLI デーモンから自アプリ名義の通知は出せない
現実解は osascript による簡易通知（送信元は Script Editor に帰属）、terminal-notifier や alerter の同梱、最小 app bundle の生成のいずれかである
Linux は notify-rust（D-Bus）で問題なく動く

- https://developer.apple.com/forums/thread/724249
- https://github.com/hoodie/notify-rust

2026-09-19 に macOS 27 で、ad hoc 署名した最小の app bundle の実行ファイルを直接起動すると、UNUserNotificationCenter を得て通知の許可状態を取得できることを確認した（[実機検証の記録](verification-2026-09.md)）
bundle に入れない実行ファイルは例外で異常終了した
jiyu はこの結果に基づき、`jiyu init` で最小の app bundle を生成し、デーモンをその実行ファイルとして動かす（[ADR 0019](../adr/0019-macos-app-bundle.md)）
