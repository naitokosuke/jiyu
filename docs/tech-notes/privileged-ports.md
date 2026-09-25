# 標準ポート 80 / 443

## macOS

Apple は pf（Packet Filter）を製品で使わないよう TN3165 で明言しており、pf 前提の転送は避ける
Mojave 以降、`0.0.0.0` へのワイルドカード bind は 1024 未満でも root 不要になった
127.0.0.1 など特定アドレスへの bind は依然 root を要するため、非 root の直接 bind は全インターフェース公開とセットになる
loopback 限定の待ち受けが要る場合も、launchd のソケット渡しで launchd 側に bind させれば sudo なしで済むとされる
puma-dev は LaunchAgent と launchd のソケット渡し（launch_activate_socket）で、sudo なしに 80 / 443 を取得して永続化している

- https://developer.apple.com/documentation/technotes/tn3165-packet-filter-is-not-api
- https://github.com/puma/puma-dev/blob/master/dev/launch/launch_darwin.go
- https://zameermanji.com/blog/2024/1/5/binding-to-privileged-ports-without-root-on-macos/

pf 非推奨と puma-dev の方式は確認できた
bind の挙動はローカル実機（macOS 26、非 root）で実測し、0.0.0.0:81 / 443 は成功、127.0.0.1:81 / 443 は Permission denied だった（Apple 公式リリースノートでの明文化は未発見）
特定アドレスを launchd 経由で bind できるかは上記ブログの記述にとどまり、実測は未実施

## Linux

setcap は付与時に root が要り、capability がファイルの拡張属性に保存されるためバイナリを置換するたびに消える
sysctl `ip_unprivileged_port_start` はシステム全体に穴を開ける
nftables redirect はルール設置時に root、localhost 宛には OUTPUT チェーンの別ルールが要る
systemd socket activation は system 側ユニット（設置時に一度だけ root、更新耐性あり）で取れるが、`systemctl --user` では特権ポートを bind できない

- https://docs.kernel.org/networking/ip-sysctl.html
- https://man7.org/linux/man-pages/man7/capabilities.7.html
- https://man7.org/linux/man-pages/man8/setcap.8.html
- https://wiki.nftables.org/wiki-nftables/index.php/Performing_Network_Address_Translation_(NAT)
- https://github.com/containers/podman/discussions/20786

確度は確認できた
system socket unit を第一候補、setcap を第二候補とする
