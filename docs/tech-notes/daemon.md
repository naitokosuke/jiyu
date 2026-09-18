# デーモン常駐

## 自動起動と制御ソケット

macOS は `~/Library/LaunchAgents` へ plist を置き `launchctl bootstrap gui/$UID` でロードする（sudo 不要）
SMAppService は app bundle 前提のため CLI では使えない
Linux は `systemctl --user enable` で、開発機の graphical login なら linger 不要
制御ソケットは Linux が `$XDG_RUNTIME_DIR`（0700）、macOS は確立した単一慣習がなく短いパスを選ぶ
Unix ドメインソケットのパス長制限は macOS 104 / Linux 108 バイトで、深いパスで超過する事故が既知である
Unix ドメインソケット上の HTTP と JSON は axum が公式に例を提供する

- https://developer.apple.com/documentation/servicemanagement/smappservice
- https://specifications.freedesktop.org/basedir-spec/latest/

確度は確認できた

## ローカルネットワーク許可（macOS 15 以降）

TN3179 によれば、許可対象は送信側（LAN 宛の接続、`.local` の DNS 解決、Bonjour の登録と参照と解決、multicast と broadcast の送受信）である
受信の TCP の listen と accept は許可不要
Terminal や SSH から起動した CLI とその子プロセスは自動で許可されるが、LaunchAgent は自動許可されない
127.0.0.1 への転送のみなら LAN 通信に当たらず許可不要と考えられる

- https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy

許可対象の区分は確認できた
CLI デーモンでの UX 不安定は複数のフォーラム報告に基づく推測（確度高）
