# デスクトップ通知

macOS は UNUserNotificationCenter が app bundle 必須で、署名なし CLI デーモンから自アプリ名義の通知は出せない
現実解は osascript による簡易通知（送信元は Script Editor に帰属）、terminal-notifier や alerter の同梱、最小 app bundle の生成のいずれかである
Linux は notify-rust（D-Bus）で問題なく動く

- https://developer.apple.com/forums/thread/724249
- https://github.com/hoodie/notify-rust
