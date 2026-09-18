# macOS では jiyu init で最小の app bundle を生成し、通知の送信元とする

## 状態

採用

## 文脈

利用体験の要件は、クリックすると URL をクリップボードへコピーするデスクトップ通知を求める

macOS で通知を出す UNUserNotificationCenter は app bundle を必須とし、単一バイナリのデーモンからは使えない
osascript による簡易通知は送信元が Script Editor に帰属し、クリックを受け取れない
terminal-notifier などの同梱は外部依存を増やし、単一バイナリの方針と両立しない

## 決定

`jiyu init` で、ユーザー領域に最小の app bundle を生成する
bundle の実行ファイルは jiyu のバイナリそのものとし、通知の送信とクリックの受け取りだけを担う
デーモンは通知を出すときにこの bundle を介する

配布物は単一バイナリのままとし、bundle は導入後に jiyu 自身が作る
バイナリの更新後は、デーモンが起動時に bundle の中身を新しいバイナリに合わせて作り直す
`jiyu uninstall` で bundle を取り除く

通知の許可状態は `jiyu doctor` で診断し、許可されていない場合は通知を使わずに縮退する

## 根拠

bundle を配布物に含めると、Homebrew とインストールスクリプトのどちらでも単一ファイルとして扱えなくなる
導入後に生成すれば、配布の形は変えずに、通知に要る bundle の識別子だけを得られる

bundle の名義で通知すれば、通知の送信元が jiyu として表示され、通知の許可も jiyu として一度だけ求められる

## 帰結

ad hoc 署名の bundle から UNUserNotificationCenter で通知を出し、クリックを受け取れるかは未検証である
受け取れない場合は、通知のクリックでのコピーを諦め、通知は URL を示すだけにとどめる

Homebrew による更新は bundle を置き換えないため、デーモンの起動時の作り直しに依存する
更新からデーモンの入れ替えまでの間は、古い bundle が通知を出しうる

LaunchAgent として動くデーモンにローカルネットワーク許可を与える経路としても、この bundle が使える可能性があるが、検証していない（[ADR 0010](0010-control-api-uds.md) の帰結）

## 参照

[デスクトップ通知](../tech-notes/desktop-notifications.md)、[デーモン常駐](../tech-notes/daemon.md)、[実機で検証すべき残課題](../tech-notes/open-questions.md)
