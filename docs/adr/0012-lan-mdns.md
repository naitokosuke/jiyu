# LAN 公開を OS の mDNS 実装への登録で実現する

## 状態

採用

## 文脈

LAN 上の別端末や実機のブラウザから、払い出した Worktree の URL にアクセスしたい
`.localhost` は loopback へ解決するため、そのままでは別端末から使えない

## 決定

`<repo>.<branch>.local` を自端末の LAN IP として広告する
広告そのものは macOS の Bonjour と Linux の Avahi へ委譲し、対象のホスト名を個別に登録する

この機能は既定で無効とし、オプトインで有効化する

## 根拠

mDNS のホスト名広告は単一ラベルが基本であるため、多ラベルの名前を登録できるかが前提条件になる
macOS 26.5.2 の実機で `dns-sd -P` により `foo.bar.local` と `a.foo.bar.local` を広告したところ、いずれも登録に成功し、自ホストからは A レコードの取得と `getaddrinfo` 経由の解決の双方が通った
ラベル数による差は観測されなかった

macOS 15 以降、mDNS の広告、`.local` の解決、LAN 宛の接続はローカルネットワーク許可の対象になる
許可の結果は利用者の操作に依存するため、機能の成否を許可に賭けるわけにはいかない

## 帰結

許可が得られない場合は LAN IP を直接指定した URL へ縮退する

LAN 上の別端末、とくに iOS と Android からの多ラベル名の解決は未検証である
Linux の Avahi で多ラベル名を登録できるかも未検証である

モバイル実機の HTTPS は Root CA の手動導入が前提になる
iOS は証明書の導入に加えて信頼設定の有効化まで案内が要り、Android は導入しても対象がブラウザに限られる

信頼できる LAN での利用を前提とし、公衆 Wi-Fi 向けのアクセス制御は範囲外とする
そのぶん公開状態を隠さない表示が要る

## 参照

[名前解決](../tech-notes/name-resolution.md)、[デーモン常駐](../tech-notes/daemon.md)、[実機で検証すべき残課題](../tech-notes/open-questions.md)
