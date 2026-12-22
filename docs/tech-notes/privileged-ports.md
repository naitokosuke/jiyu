# 標準ポート 80 / 443

## macOS

Apple は TN3165 で pf (Packet Filter) を製品で使用しないよう明言しているため、pf を前提とする転送は避けます。

Mojave 以降、`0.0.0.0` へのワイルドカード bind は、1024 未満のポートでも root が不要になりました。
127.0.0.1 などの特定アドレスへの bind には、依然として root が必要です。
そのため、root を使わずに直接 bind すると、全インターフェースへの公開が避けられません。

loopback に限定して待ち受けたい場合も、launchd のソケット渡しで launchd に bind させれば、sudo 無しで済むとされています。
puma-dev は、LaunchAgent と launchd のソケット渡し (launch_activate_socket) により、sudo 無しで 80 / 443 を取得して永続化しています。

* https://developer.apple.com/documentation/technotes/tn3165-packet-filter-is-not-api
* https://github.com/puma/puma-dev/blob/master/dev/launch/launch_darwin.go
* https://zameermanji.com/blog/2024/1/5/binding-to-privileged-ports-without-root-on-macos/

pf が非推奨である点と puma-dev の方式は「確認できた」です。
bind の挙動は、ローカル実機 (macOS 26、非 root) で実測しました。
0.0.0.0:81 / 443 は成功し、127.0.0.1:81 / 443 は Permission denied でした。
この挙動を明文化した Apple 公式のリリースノートは見つかっていません。
特定アドレスを launchd 経由で bind できるかは上記のブログが記述しているだけで、実測はしていません。

## Linux

Linux で特権ポートを取得する方法は 4 つあり、いずれにも制約があります。

* setcap は、付与時に root が必要です。capability はファイルの拡張属性に保存されるため、バイナリを置き換えるたびに消えます。
* sysctl の `ip_unprivileged_port_start` は、システム全体に穴を開けます。
* nftables の redirect は、ルールの設置時に root が必要です。localhost 宛の通信には、OUTPUT チェーンに別のルールが必要です。
* systemd の socket activation は、system 側のユニットであれば取得できます。設置時に一度だけ root が必要で、更新にも耐えます。`systemctl --user` では特権ポートを bind できません。

jiyu は、jiyu が持つ自分の複製に setcap で capability を付け、systemd の利用者のサービスとして動かします ([ADR 0047](../adr/0047-linux-standard-ports.md))。
system 側の socket unit は、ソケットを利用者のサービスへ渡せず、デーモンの起動と停止と取り除きのたびに root を必要とするため採りません。

* https://docs.kernel.org/networking/ip-sysctl.html
* https://man7.org/linux/man-pages/man7/capabilities.7.html
* https://man7.org/linux/man-pages/man8/setcap.8.html
* https://wiki.nftables.org/wiki-nftables/index.php/Performing_Network_Address_Translation_(NAT)
* https://github.com/containers/podman/discussions/20786

確度は「確認できた」です。
