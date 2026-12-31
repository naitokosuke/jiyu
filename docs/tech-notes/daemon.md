# デーモン常駐

## 自動起動と制御ソケット

macOS では、`~/Library/LaunchAgents` に plist を置き、`launchctl bootstrap gui/$UID` でロードします。
この手順に sudo は不要です。
SMAppService は app bundle を前提とするため、CLI では使用できません。

Linux では `systemctl --user enable` を使用します。
開発機の graphical login であれば、linger は不要です。

制御ソケットの置き場所は、OS によらず `~/.local/state/jiyu/run/` (0700) です。
`XDG_RUNTIME_DIR` は読みません。
ssh、cron、`sudo -u` のシェルには無いことがあり、systemd のデーモンと CLI で場所がずれるためです。
Unix ドメインソケットのパス長には macOS で 104、Linux で 108 バイトの制限があり、深いパスで超過する事故が知られています。
Unix ドメインソケット上で HTTP と JSON をやり取りする例は、axum が公式に提供しています。

* https://developer.apple.com/documentation/servicemanagement/smappservice
* https://specifications.freedesktop.org/basedir-spec/latest/

確度は「確認できた」です。

## ローカルネットワーク許可（macOS 15 以降）

TN3179 によれば、ローカルネットワーク許可の対象は送信側の通信です。
具体的には、LAN 宛の接続、`.local` の DNS 解決、Bonjour の登録・参照・解決、multicast と broadcast の送受信が対象になります。
受信側の TCP の listen と accept には許可が要りません。

Terminal や SSH から起動した CLI とその子プロセスは、自動で許可されます。
LaunchAgent は自動では許可されません。
127.0.0.1 への転送だけであれば、LAN 通信に当たらないため許可は不要と考えられます。

* https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy

許可対象の区分は「確認できた」です。
CLI デーモンでの UX が不安定になる点は、複数のフォーラム報告に基づく「推測」です (確度は高いと見ています)。
