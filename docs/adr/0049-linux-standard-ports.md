# Linux では、jiyu が持つ自分の複製に cap_net_bind_service を付け、systemd の利用者のサービスとして動かす

## 状態

採用。

[ADR 0006](0006-standard-ports.md) の Linux の部分 (system 側の socket unit を第一候補、setcap を第二候補とする) を置き換えます。

## 文脈

jiyu は、標準ポートを使えない間は URL を割り当てません ([ADR 0006](0006-standard-ports.md) の「改定」)。
Linux には標準ポートを取得する経路が無く、Linux では URL を一度も割り当てていませんでした。

要件の権限境界は、特権を必要なときにだけ、利用者のコマンドの直後に求めると定めています。
`jiyu uninstall` は、`jiyu init` が設置したものをすべて取り除きます。
経路は、この 2 つに照らして選びます。

候補は次の 4 つです ([標準ポート 80 / 443](../tech-notes/privileged-ports.md))。

* system 側の systemd socket unit で 80 と 443 を bind し、ソケットをデーモンへ渡す。
* `setcap cap_net_bind_service=+ep` でバイナリに capability を付け、デーモンが自分で bind する。
* sysctl の `net.ipv4.ip_unprivileged_port_start` を下げる。
* systemd の利用者の socket unit で 80 と 443 を bind する。

## 決定

`jiyu init` は、jiyu のバイナリを jiyu のデータディレクトリ (`~/.local/share/jiyu/bin/jiyu`) へ複製します。
その複製にだけ、`sudo setcap cap_net_bind_service=+ep` で capability を付けます。
sudo がパスワードを求めるのは、この一度だけです。
`sudo` と同じく `setcap` も、決まった場所 (`/usr/sbin`、`/sbin`、`/usr/bin`、`/run/current-system/sw/bin`) にあるものを絶対パスで呼びます。
`secure_path` を設定していない sudo は、呼び出した利用者の `PATH` からコマンドを探すためです。
複製のモードは 0700 にします。
ホームディレクトリを辿れる他のアカウントが複製を実行すると、利用者のデーモンより先に 80 と 443 を取り、利用者の `*.localhost` への通信を受け取れてしまうからです。
`setcap` の直前には、複製を `O_NOFOLLOW` で開き、利用者が所有する通常のファイルでモードが 0700 であることを確かめてから、複製の実際のパスを `setcap` に渡します。
`setcap` はシンボリックリンクを受け付けないため、開いたファイル (`/proc/<pid>/fd/<n>`) は渡せません。
sudo が戻った後、開いたままのファイルとそのパスにあるファイルのデバイスと inode が一致することを確かめ、一致しなければ付与を失敗として扱います。
パスワードを待つ間に複製が差し替えられても、別のファイルに capability が付いたことに気付かないままにはなりません。
内容が同じでもモードが 0700 でない複製は、作り直して 0700 にします。

デーモンは、systemd の利用者のサービス (`~/.config/systemd/user/jiyu.service`) として、ログイン時にその複製から起動します。
デーモンは、`127.0.0.1` と `::1` の 80 と 443 を自分で bind します。
`127.0.0.1` の 80 と 443 のどちらかを bind できなければ、すべてを手放して非特権のポートで待ち受けます。
`::1` を bind できないときは、IPv4 だけで標準ポートを使います。

標準ポートを持たない理由は、bind の失敗の種類ごとに `jiyu ls` の先頭と `jiyu doctor` に示します。

* `EADDRINUSE` のときは、使っているこの利用者のプロセスを名指しします。
  見えないときは、別の利用者のものとして調べ方を示します。
* `EACCES` のときは、複製が capability を持たないことを示します。
  持っているのに断られたときは、nosuid でマウントされたファイルシステムが capability を無視することを示します。

ほかのプロセスが標準ポートを使っていた場合は、macOS と同じく、空いたことを接続で確かめてからデーモンが入れ替わります ([ADR 0006](0006-standard-ports.md) の「改定」)。
Linux では、デーモンが失敗の終了コードで終わり、systemd の `Restart=on-failure` が次のデーモンを起動します。
次のデーモンは、起動時に標準ポートを bind し直します。
繰り返しを防ぐ 2 つの条件 (3 回続けて空いていること、前回から 15 分) は、macOS と同じです。
capability が無いために断られた場合は、入れ替わっても結果が変わらないため、入れ替わりません。

複製は、利用者のコマンド (`jiyu init`、`jiyu daemon start`、`jiyu doctor --fix`) の中でだけ作り直します。
作り直した複製は capability を失うため、その場で sudo に付け直しを求めます。
デーモンが自分で複製を作り直すことはしません。
macOS の app bundle の入れ替え ([ADR 0019](0019-macos-app-bundle.md)) は、Linux では行いません。

`jiyu doctor --fix` は、複製と capability とサービスを設置し直します。
`jiyu uninstall` は、サービスを止めて無効にし、ユニットファイルと複製を消します。
capability は複製のファイルの拡張属性にあるため、複製を消せば消えます。
取り除くのに sudo は要りません。

## 根拠

system 側の socket unit は、更新にも耐えます。
しかし、ソケットを受け取れるのは同じ system 側のサービスだけで、利用者のサービスへは渡せません。
デーモンは `User=` を指定した system 側のサービスになり、ログインではなく起動時に動き、利用者のセッションの外に置かれます。
`jiyu daemon start` と `stop` にも root が要り、`jiyu uninstall` もユニットを消すために sudo を求めます。
起動時に bind できなかった場合に取り直すにも、root で socket unit を再起動するしかありません。
特権を必要なときにだけ求めるという権限境界に、setcap より大きく反します。

sysctl の `ip_unprivileged_port_start` は、すべての利用者のすべてのプログラムに 1024 未満のポートを開きます。
jiyu のためにシステム全体の設定を変えることになるため、採りません。
ただし、管理者がすでに下げている環境では、複製に capability が無くてもデーモンは標準ポートを bind できます。

systemd の利用者のマネージャーは特権を持たないため、利用者の socket unit では 1024 未満のポートを bind できません。

setcap の弱点は、バイナリを置き換えるたびに capability が消えることです。
PATH の上の jiyu に付けると、パッケージマネージャーやインストールスクリプトが置き換えた時点で、誰も見ていない場面で標準ポートを失います。
jiyu が持つ複製に付ければ、置き換えの時機を jiyu が決められます。
置き換えるのは利用者のコマンドの中だけなので、sudo が付け直しを求める場面も、利用者のコマンドの直後に限られます。
capability を持つのが jiyu の複製だけなので、ほかのプログラムには何も開きません。

capability を持つファイルへ書き込むと、カーネルが capability を外します。
複製が書き換えられても、書き換えたものが特権を得ることはありません。
file capability は `execve` のときにだけ効き、デーモンが起動する子プロセスには引き継がれません。

## 帰結

Linux で、systemd の利用者のサービスがある環境では、`jiyu init` の後に URL を割り当てます。
自動起動も、あわせて Linux で成り立ちます。

jiyu を更新した後は、`jiyu daemon start` か `jiyu doctor --fix` を打つまで、デーモンは古い複製のまま動きます。
`jiyu doctor` は、複製が手元の jiyu と違うことを「Daemon binary」の行に示します。
直すときは、sudo が capability の付け直しを求めます。

`setcap` が無い環境 (Debian と Ubuntu では `libcap2-bin`) や、データディレクトリが nosuid でマウントされている環境では、標準ポートを使えません。
その場合も、ほかの縮退と同じく理由を示して非特権のポートで動き続けます。

信頼ストアへの登録、名前解決の補助設定、デスクトップ通知は、この決定では変わりません。
Linux では、いずれも引き続き「この OS では対応していない」を返します。

この経路は、Ubuntu 24.04 と Fedora 45 の仮想マシンで確かめました ([実機検証の記録](../tech-notes/verification-2026-12.md#linux-の標準ポート-仮想マシン))。
実機の Linux では、まだ確かめていません ([実装時に確認する事項](../tech-notes/implementation-checks.md))。

## 参照

[標準ポート 80 / 443](../tech-notes/privileged-ports.md)、[ADR 0006](0006-standard-ports.md)、[ADR 0019](0019-macos-app-bundle.md)
