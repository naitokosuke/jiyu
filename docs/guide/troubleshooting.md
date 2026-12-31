# 状態の確かめ方と直し方

jiyu は、うまく動いていない状態を隠しません。
このガイドでは、うまく動いていない状態を縮退と呼びます。
jiyu は縮退を、原因と直すためのコマンドとともに、`jiyu ls` の先頭に常に表示します。

## 状態を確かめる

まず、次のコマンドで状態を確認します。

```sh
jiyu ls
```

`jiyu ls` は、先頭に縮退と直すためのコマンドを表示します。
続けて、稼働中の開発サーバーを、URL、リポジトリ名とブランチ名、ポート、PID とともに一覧にします。
再承認が必要なプロジェクト、ブランチの食い違い、名前の連番の対応なども、あわせてここに出ます。
`--json` を付けると、同じ内容を機械で読める形で出力します。

`jiyu watch` は、URL の割り当てと撤去、縮退の発生と解消を、起きた順に追って表示します。

より詳しく調べるときは、`jiyu doctor` を使います。
`jiyu doctor` は、信頼ストアへの登録、名前解決、標準ポート、デーモンの稼働、シェルの設定、デスクトップ通知の許可などを項目ごとに診断します。
縮退している項目があれば、その項目と直す手順を示します。

## 直す

縮退を直すには、次のコマンドを実行します。

```sh
jiyu doctor --fix
```

`--fix` は、壊れている項目だけを説明したうえで直し、必要な認可だけを求めます。
OS のアップデートで証明書の信頼や名前解決が外れた場合も、`jiyu init` をやり直す必要はありません。

以前は動いていたものが動かなくなったとき、jiyu は気付いた時点でデスクトップ通知を一度だけ出し、`jiyu doctor --fix` を示します。
`jiyu init` で利用者が断った項目と、`jiyu untrust` で外した信頼は、故障として扱わず、通知もしません。
`--fix` も、断った項目を明示的な確認なしに変えることはありません。

OS の認可ダイアログが出るのは、利用者が次のコマンドを実行した直後だけです。
`jiyu init`、`jiyu trust`、`jiyu untrust`、`jiyu doctor --fix`、`jiyu uninstall` が、そのコマンドです。
常駐デーモンが自分から認可を求めることはありません。

## URL が届かない

開発サーバーを起動したのに URL が届かない場合は、`jiyu ls --all` で理由を確認してください。

```sh
jiyu ls --all
```

`--all` を付けると、停止中として保持している URL に加えて、検知したが URL を割り当てなかったプロセスとその理由を示します。
理由として出るのは、無視リストに該当した、HTTP として応答しなかった、Docker 由来だった、デバッガのポートだった、開発サーバーだと見分けられなかった、などです。
Docker 由来のポートは既定で対象外で、後で説明する `jiyu register <port>` で結び付けたものだけが対象になります。

jiyu が開発サーバーとみなすのは、登録したコマンドで起動したものだけです。
`pnpm dev`、`npm run dev`、`vp run dev`、`cargo run` などの定番のコマンドは、preset として最初から登録してあります。
`jiyu ls --all` は、登録と一致しなかったプロセスと、その祖先のコマンドラインを示し、続けて次の手順を示します。

```text
Not assigned:
port 3001  pid 4242  node  not started by a dev command (ran: node server.js, under: zsh) → start it with `jiyu run -- <command>`, add the command to `dev_commands`, or tie the port with `jiyu register <port>`
+5 not shown: 3 of jiyu's own, 2 outside your home and Git repositories  → `jiyu ls --json` lists them
```

それ以外のコマンドで起動する場合は、そのコマンドを設定の `dev_commands` に登録してください。
`jiyu run -- <command>` で起動する方法もあります。

この一覧からは、jiyu 自身が待ち受けるポートと、ホームディレクトリの外で Git のリポジトリにも属さないディレクトリで動くプロセス (macOS の AirPlay 受信や rapportd などのシステムのサービス) を省き、その数だけを最後の 1 行に示します。
省いたものも含めてすべてを見るには、`jiyu ls --json` を使ってください。
各項目の `whose` が、利用者のもの (`user`)、jiyu 自身のもの (`jiyu`)、システムのもの (`system`) のどれかを示します。

テストの実行中に立ち上がるサーバー (`cargo test` や `pnpm test` の下で立ち上がるもの) は、登録したコマンドと一致しません。
そのため、こうしたサーバーに URL は割り当てられません。

開発サーバーによっては、起動したコマンドラインを読めないことがあります。
Puma (Rails の既定)、Unicorn、Sidekiq、gunicorn は、起動時に自分のプロセスのタイトルを書き換えます。
macOS ではこの書き換えがコマンドラインごと消してしまうため、登録と照合できるコマンドが残りません。
このとき `jiyu ls --all` は、「何を起動したか名乗らない」ことと、そのプロセスが名乗っているタイトルを示します。

この場合は、`jiyu run -- <command>` で起動してください。
`jiyu run` はプロセスの外にも印を残すため、タイトルを書き換える開発サーバーも見分けることができます ([ADR 0025](../adr/0025-run-marks-outside-the-process.md))。

コマンドからは見分けられない場合もあります。
Docker が公開したポート、別の利用者の権限で動くプロセス、仮想マシンやリモートから転送しているポートが、それに当たります。
この場合は、そのディレクトリで `jiyu register <port>` を実行して、ポートを結び付けてください。
結び付けたポートは、何が起動したかによらず、待ち受けていれば URL を得ます ([ADR 0024](../adr/0024-registered-ports.md))。

`jiyu ls --all` の一覧にも出てこない場合は、検知そのものができていません。
その原因は、`jiyu doctor` で確認してください。

## 開発サーバーがアクセスを拒否した

フレームワークによっては、ホスト名の検証などで、プロキシ経由のアクセスを既定で拒否します。
jiyu はこの拒否を検出すると、拒否の応答の代わりに案内ページを表示します。
案内ページには、プロジェクトのどのファイルにどう書き足せばよいかが、そのまま適用できる差分で示されます。
同じ差分は、`jiyu doctor` にも出ます。

jiyu がプロジェクトのファイルを書き換えることはありません。
差分を適用するかどうかは、利用者が決めてください。

## 標準ポートを使えない

ほかのプロセスが 80 番や 443 番を使っている場合などは、jiyu は別のポートで待ち受け、デーモンとしては動き続けます。
ただし、ポート番号の無い URL をその別のポートへ届ける手立てはありません。
そのため、この間 jiyu は URL を渡しません。

具体的には、新しい URL を割り当てず、ブラウザでも開かず、通知も出しません。
ポート番号の付いた URL を代わりに渡すこともしません。
`jiyu ls` の先頭と `jiyu doctor` が、URL を渡せないこととその理由、何が 80 番と 443 番を使っているかを示します。
`jiyu url` と `jiyu open` も、同じ理由を返して失敗します。

すでに割り当てた名前は消えません。
標準ポートが空けば、同じ名前のまま割り当てが再開します。

ポートを空けたあとに実行するコマンドはありません。
jiyu は、数十秒のあいだ空いたままであることを確認してから、自分で標準ポートを取り直します。

このとき、常駐デーモンは入れ替わります。
ソケットを開くのは launchd で、launchd がそれを bind するのはジョブを読み込むときだけです。
そのため、取り直しには読み込み直しが必要です ([ADR 0006](../adr/0006-standard-ports.md))。
入れ替わりで失われる接続はありません。
標準ポートを持たない jiyu は URL を一つも渡しておらず、プロキシは何も運んでいないためです。

待たずにすぐ取り直させたいときは、`jiyu doctor --fix` を実行してください。

## 専用のブラウザが使えない

[`jiyu browser`](commands.md#jiyu-browser-url) で開く専用のブラウザは、HTTPS をすべてデーモンの 8481 番のポートへ送ります。
ほかのプロセスがこのポートを使っていると、デーモンはそこで待ち受けられず、インターセプトは働きません。

`jiyu doctor` の `Interception` の行が、そのポートを使っているプロセスの PID とプロセス名を示します。
そのプロセスを止めれば、デーモンは数秒のうちに自分でポートを取り直します。
デーモンを起動し直す必要はありません。
ほかの利用者のプロセスであれば、管理者がそれを調べるためのコマンドを示します。

承認済みのプロジェクト設定が [`intercept`](project-config.md#インターセプトの対象) を記述している間は、この状態を `jiyu ls` の先頭にも示します。
記述していない間は、インターセプトするものが無く、失うものもありません。
そのため、`jiyu doctor` にだけ示します ([ADR 0042](../adr/0042-interception-port-as-a-degradation.md))。

## 名前が解決できない

ほとんどの環境では、追加の設定なしで `.localhost` の名前が解決されます。
解決できない環境では、`jiyu init` の補助設定で対処します。

`jiyu doctor` の `Name resolution` の行が、現在どちらの状態なのかを示します。

```
✗ Name resolution  *.localhost does not resolve to loopback; Safari, curl, and SSR cannot reach jiyu's names; /etc/resolver/localhost would send them to jiyu's own DNS
  fix: jiyu doctor --fix
```

`jiyu doctor --fix` は、`/etc/resolver/localhost` を置き、デーモンを起動し直します。
このファイルは、`.localhost` で終わる名前の問い合わせだけを jiyu の DNS (`127.0.0.1` の 8453 番) へ送ります。
jiyu は、その問い合わせにループバックのアドレスで答えます。
ほかの名前は拒否し、どこへも転送しません ([ADR 0003](../adr/0003-name-resolution.md))。
書き込みに sudo のパスワードが必要なのは、最初の一度だけです。

jiyu の書いたものではない `/etc/resolver/localhost` がすでにある場合、`jiyu doctor --fix` はそれを置き換えず、次のように伝えます。

```
! "Name resolution" could not be fixed: /etc/resolver/localhost is already there and is not the file jiyu writes, so jiyu will not replace it; if *.localhost should go to jiyu's DNS, move it out of /etc/resolver (`sudo mv /etc/resolver/localhost /etc/resolver.localhost.bak`) and run the command again
```

ほかのツールのファイルや、jiyu のファイルに行を書き足したものがこれに当たります。
中身を残したまま jiyu の DNS を使うには、示されたとおりに `/etc/resolver` の外へ退けてから `jiyu doctor --fix` を実行し直してください。

ファイルは置いてあるのに解決しない場合は、jiyu の DNS が立ち上がっていません。
デーモンはこのファイルを起動時に読むため、ファイルより先に起動していると気付きません。
この場合も `jiyu doctor` がそのことを示し、`jiyu doctor --fix` がデーモンを起動し直します。

Linux には、`/etc/resolver` に当たる仕組みがありません。
systemd-resolved のある環境なら、追加の設定は必要ありません。

どちらも使えない場合の最終手段は、`jiyu hosts add` で名前を一つずつ `/etc/hosts` に書き込むことです ([コマンド一覧](commands.md#診断と修復))。
Linux で解決できないときと、`/etc/resolver/localhost` を断ったときに、`jiyu doctor` がこの方法を示します。
書き込むたびに sudo のパスワードが必要です。
また、あとから割り当てた名前は、もう一度実行するまで解決しません。
足りない名前は、`jiyu doctor` と `jiyu ls` の `Name resolution` の行に挙がります。

```
✗ Name resolution  *.localhost does not resolve to loopback by itself, and /etc/hosts has jiyu's names but not fix.shop.localhost, which Safari, curl, and SSR cannot reach; `jiyu hosts add` writes them
```

`jiyu hosts remove` と `jiyu uninstall` は、jiyu が書き込んだ行だけを取り除きます。

## 設定した TLD にならない

設定の `tld` を変えても、Root CA を作り直すまで URL は元の TLD のままです ([設定ファイル](configuration.md))。
`jiyu doctor` の `TLD` の行が、そのことを示します。

```
✗ TLD              the config asks for .test, but jiyu's CA vouches only for .localhost, so every URL still ends in .localhost; `--fix` makes a CA for .test, trusts it and restarts the daemon, and the names jiyu has given out move to .test
  fix: jiyu doctor --fix
```

`jiyu doctor --fix` を実行すると、Root CA が作り直されます。
`.test` と `.internal` はどのブラウザも自分では解決しないため、同じ実行で `Name resolution` の行も直します。

## プロキシが設定されている

`HTTPS_PROXY` などが設定された環境では、curl、Bun、Python は jiyu の名前もプロキシへ送ります。
プロキシはこの名前を知らないため、要求は開発サーバーに届きません。

jiyu は、シェルのフック、`jiyu run`、`jiyu ca-env` の三つの経路で、`NO_PROXY` と `no_proxy` に `.localhost` を足します ([ADR 0026](../adr/0026-proxy-bypass-for-jiyus-tld.md))。
すでにある除外リストは置き換えません。
フックを入れていれば、新しく開いたシェルではそのまま届きます。

この経路の外から起動したクライアントは、渡された環境をそのまま使います。
その場合は、`jiyu doctor` の `Clients` の行が、プロキシを理由として示します。

```
✗ Clients          curl, bun, python3 send https://jiyu-doctor.localhost to the proxy instead of opening it
  curl: curl: (7) Failed to connect to 127.0.0.1 port 9 after 0 ms: Couldn't connect to server
  HTTPS_PROXY is http://127.0.0.1:9 and `.localhost` is not in NO_PROXY here, so curl, bun, python3 hand jiyu's names to the proxy instead of to the dev server
```

今のシェルだけを直すなら、`eval "$(jiyu ca-env)"` を実行してください。
一つのコマンドだけを直すなら、`jiyu run -- <command>` で起動してください。

OS 自身のプロキシ設定 (システム設定のプロキシ) は、jiyu が書き換えません。
ブラウザについては、Chromium が `*.localhost` を暗黙に除外するため、既定の TLD なら影響を受けないと考えられます。
プロキシを起動時の引数で指定した Chrome 159 では、除外されることを確かめています。
OS のプロキシ設定を通した場合は、実機では確認していません。

## デーモンにつながらない

デーモンにつながらないことには、`jiyu doctor` ではなく、`jiyu ls`、`jiyu url`、`jiyu watch` などを実行したときに気付くことになります。
そのため、デーモンに尋ねるコマンドは、デーモンにつながらなかったときに、つながらない理由と次にする操作をその場で示します。
`jiyu ls`、`jiyu url`、`jiyu open`、`jiyu watch`、`jiyu port`、`jiyu cors`、`jiyu logs`、`jiyu hosts add`、`jiyu register <port>` が、そのコマンドです。

```
$ jiyu url
error: No jiyu daemon answers at /Users/you/.local/state/jiyu/run/jiyu.sock. The daemon started 3 times in 20 seconds and launchd has stopped restarting it; `jiyu logs` has what it wrote before each. `jiyu doctor --fix` starts it again.
```

jiyu のエラーは、どのコマンドでも `error:` で始まり、何が起きたかと次に何をすればよいかを示します。
原因をさらにたどるときは、`JIYU_DEBUG=1 jiyu url` のように実行すると、エラーの連鎖をすべて表示します。

示す状態は次の四つで、それぞれ直し方が異なります。

* 繰り返し落ちて、launchd が起動をやめた状態
* `jiyu init` をまだ済ませておらず、自動起動を登録していない状態
* `jiyu init` で自動起動を断ったため、デーモンを起動するものが無い状態
* 登録はあるのに、launchd がその job を持っていない状態 (`jiyu daemon stop` で止めた後も、この状態です)

`jiyu init` をまだ済ませていない状態では `jiyu init` を、ほかの状態では `jiyu doctor --fix` を案内します。
`jiyu browser` と `jiyu doctor` も、`jiyu init` をまだ済ませていないマシンでは `jiyu init` を案内します。

どれでもない場合 (job はあるのにソケットが答えないなど) は、そのことを示したうえで `jiyu doctor --fix` に案内します。

この判定では、まず起動時刻の記録を読み、次に自動起動の plist を確認します。
それでも決まらなければ、`launchctl` に尋ねます。
デーモンが答えた場合は、何も読みません。

デーモンが異常終了した場合は自動で再起動し、割り当てた URL と承認の記録は失われません。
再起動までは、10 秒ほど空きます。

異常終了が短時間に繰り返された場合は、再起動を止めます。
具体的には、1 分のあいだに 3 回目の起動になったデーモンは、何も立ち上げずにそのまま終了します。
起動した時刻は `~/.local/state/jiyu/starts.json` に記録してあり、デーモンはこれを見て判断します。
Ctrl-C や `jiyu daemon stop` で止めた後の起動は、異常終了に数えません。

止まったことは、`jiyu doctor` の `Daemon` の行に出ます。

```
✗ Daemon           crashing: 3 starts in 24 seconds, the last 2 minutes ago; launchd is no longer restarting it
  `jiyu logs` has what it wrote before each of them
  fix: jiyu doctor --fix
```

起動していないことと、繰り返し落ちていることは別の状態で、直し方も異なります。
そのため、行を分けて示します。
落ちた原因そのものは、`jiyu logs` で確認してください。

```sh
jiyu logs
```

原因を直したあとにデーモンを動かし直すには、`jiyu daemon start` を使います。
`jiyu doctor --fix` でも、同じことができます。
どちらも記録した起動時刻を消してから起動するため、前の周回の回数は持ち越しません。

このときも、自動起動の登録は解除されません。
次のログインでもデーモンは起動しますが、原因が直っていなければ 3 回目でまた止まります。

デーモンを手で止めるには、`jiyu daemon stop` を使います。
自動起動の登録は解除されず、次のログイン時に再び起動します。

## デーモンが起動しない

`jiyu init`、`jiyu daemon start`、`jiyu doctor --fix` は、デーモンを起動したあと、10 秒のあいだ答えを待ちます。
答えなければ、次のように示して失敗します。

```
error: the jiyu daemon did not answer within 10 seconds of starting; `jiyu logs` shows what it wrote (/Users/you/.local/state/jiyu/daemon.log), and `jiyu doctor` checks the rest
```

起動できなかった理由は、デーモンがログに書いています。
`jiyu logs` でデーモンに尋ねられないときは、示されたファイルを直接開いてください。

launchd が job の読み込みや起動を拒んだ場合は、launchd が返した理由を示します。
続けて、`jiyu doctor` か `jiyu doctor --fix` を案内します。
`jiyu daemon start` が `jiyu init` の実行を促した場合は、自動起動をまだ登録していません。
`jiyu init` を実行してください。

`jiyu daemon run` が次のように示して失敗した場合は、別のデーモンがすでに動いています。

```
error: another jiyu daemon is already running on /Users/you/.local/state/jiyu/run/jiyu.sock; stop it with `jiyu daemon stop`, or with Ctrl-C where `jiyu daemon run` is running, before starting another
```

デーモンは一つのマシンに一つだけ動きます。
launchd が起動したものは `jiyu daemon stop` で、`jiyu daemon run` で起動したものはその端末の Ctrl-C で止めてから、起動し直してください。

## デーモンが要求を受け付けない

デーモンには届いたのに、要求が受け付けられないことがあります。
そのときは、次のように、要求したパスとデーモンの答えを示します。

```
error: the jiyu daemon answered 404 Not Found to /v1/servers; the daemon may be another version of jiyu than this one: `jiyu doctor` compares the two, and `jiyu doctor --fix` restarts it
```

よくある原因は、動いているデーモンが手元の jiyu と別の版であることです。
デーモンは自分の起動元のバイナリが入れ替わると自分で入れ替わりますが、別の場所に入れた jiyu を実行した場合などは入れ替わりません。
`jiyu doctor` の `Daemon binary` の行が二つの版を示し、`jiyu doctor --fix` がデーモンを起動し直します。

`jiyu doctor --fix` は、稼働中のデーモンを止めてから、jiyu.app を手元の jiyu で作り直して起動します。
そのため、起動し直したデーモンは手元の jiyu と同じ版になります。
古いデーモンからは読み取れない `Standard ports` などの行は `?` で示され、`Daemon binary` の行を直すと読み取れるようになります。

`--fix` が起動し直すのは、launchd が起動したデーモンだけです。
`jiyu daemon run` で起動したデーモンは止めず、その端末の Ctrl-C で止めてから起動し直すよう示します。
自動起動の登録も、そのデーモンが動いている間は行いません。
`jiyu daemon start` も、そのデーモンが動いている間は起動せず、同じ手順を示して失敗を返します。
launchd が起動するデーモンと同時には動かせないためです。

`500 Internal Server Error` のように、デーモン自身が失敗したことを示す答えの場合は、`jiyu logs` を案内します。

## sudo を求める操作が失敗した

`/etc/resolver` と `/etc/hosts` への書き込みと削除には、sudo を使います。
パスワードを入力しなかったり、間違えたりすると、次のように示して失敗します。

```
error: `sudo /usr/bin/tee` did not succeed (exit status: 1); sudo needs your password here, so run the command again to retry
```

同じコマンドをもう一度実行して、パスワードを入力してください。
Root CA の登録が失敗した場合は、jiyu は手で登録する手順を示し、そのほかの設定を続けます ([導入と撤去](getting-started.md#jiyu-init-を実行する))。

Root CA を System キーチェーンから取り除けなかった場合は、`jiyu untrust` が次のように示して失敗を返します。

```
! Removing it failed: `sudo security remove-trusted-cert` did not succeed (exit status: 1)
  Keychain Access can remove "jiyu Local Root CA" from the System keychain by hand.
```

`jiyu trust --renew` では、`removing the old CA from the trust store failed` で始まるエラーを示し、CA を作り直さずに終わります。
もう一度実行してパスワードを入力するか、キーチェーンアクセスで System キーチェーンから "jiyu Local Root CA" を手で削除してください。
"jiyu Local Root CA" という名前の証明書の SHA-1 フィンガープリントを読めなかった場合も、sudo を求める前に同じように失敗します。

## jiyu run がコマンドを起動できない

`jiyu run -- <command>` に渡したコマンドが見つからなければ、次のように示して失敗します。

```
error: running pnpx: there is no such command; check its spelling, and that it is installed and on PATH
```

コマンド名の綴りと、そのコマンドを導入してあるか、`PATH` の通った場所にあるかを確認してください。
`jiyu run` は、`--` のあとの最初の語をコマンドとして、シェルを介さずに起動します。
そのため、シェルのエイリアスや関数は使えません。

## ログの警告とエラーを読む

デーモンがログに書く `WARN` と `ERROR` の行は、何についての失敗かを、ファイル、アドレス、ポート、PID のいずれかで示します。
直し方がある場合は、行の中に続けて示します。
よく目にする行と、その直し方は次のとおりです。

### 待ち受けられなかった

```
ERROR jiyu::daemon::listeners: the proxy could not listen on 127.0.0.1:8443, because another program listens there; `lsof -nP -iTCP:8443 -sTCP:LISTEN` names it; stop it, then start jiyu again with `jiyu daemon stop` and `jiyu daemon start` addr=127.0.0.1:8443 err=Address already in use (os error 48)
```

launchd から標準ポートを受け取れなかったデーモンは、8480 番と 8443 番で待ち受けます ([標準ポートを使えない](#標準ポートを使えない))。
そのポートもほかのプログラムが使っていると、この行が出ます。
示された `lsof` のコマンドで使っているプログラムを確かめ、止めてから、デーモンを起動し直してください。

jiyu の DNS が 8453 番で待ち受けられなかった場合は、`jiyu's DNS could not listen` で始まる行が出ます。
このとき名前を解決できるのは、自分で解決するブラウザだけです ([名前が解決できない](#名前が解決できない))。

### HTTPS が使えない

```
ERROR jiyu::daemon: HTTPS is unavailable, because jiyu could not load its CA; `jiyu trust --renew` makes a new one, which the next daemon that starts uses dir=/Users/you/.local/share/jiyu/ca err=...
```

`dir` の Root CA を読み込めなかったため、デーモンは HTTPS で待ち受けていません。
`err` が、読めなかったファイルと理由を示します。
`jiyu trust --renew` で Root CA を作り直し、デーモンを起動し直してください。

### 保存できなかった

```
ERROR jiyu::daemon::records: saving the assignments failed; it is written again at the next change, once what the error names is fixed err=writing /Users/you/.local/share/jiyu/assignments.json: No space left on device (os error 28)
```

割り当てた名前や承認などを保存できませんでした。
`err` の `writing` に続くのが、書けなかったファイルです。
ディスクの空きと、ファイルとそのディレクトリの持ち主を確かめてください。
デーモンは、次に内容が変わったときに書き直します。

### 名前の記録を読めなかった

```
WARN jiyu::store: could not read the assignments, so every dev server is named again; the old file is kept beside it file=/Users/you/.local/share/jiyu/assignments.json moved_to=/Users/you/.local/share/jiyu/assignments.json.unreadable reason=...
```

起動時に、割り当てた名前の記録を読めませんでした。
デーモンは、読めなかったファイルを `moved_to` へ移し、空の記録から始めます。
そのため、開発サーバーには名前が付け直されます。
移したファイルは消さずに残しています。

### 設定を読めなかった

```
ERROR jiyu::config: the config file has an error; keeping the last good config until the file is fixed err=reading /Users/you/.config/jiyu/config.toml: ...
```

設定ファイルを読めなかったため、最後に読めた設定のまま動いています。
`err` が、ファイルと誤りの箇所を示します。
ファイルを直せば、デーモンは起動し直さずに読み直します。

`a key in the config file is not read` の行は、読まない項目を `file` のファイルに書いていることを示します。
`config.toml is beside it` の行は、`config.toml` と `config.json` の両方があり、`file` のほうを読んでいないことを示します。

### 統一 Origin のポートを確保できない

```
WARN jiyu::daemon::reserve: the port of this project's unified origin is taken; jiyu is not taking it until `jiyu port --take 3000` says to port=3000 project=shop pid=4121
```

統一 Origin のポートを、`pid` のプロセスが使っています ([CORS と認証](cors-and-auth.md))。
`jiyu port --take` を実行すると、そのプロセスを止めてよいかを尋ねてから確保します。

`two projects declare this unified origin` の行は、二つのプロジェクトが同じポートを統一 Origin にしていることを示します。
そのポートを使えるのは先に記述したほうだけです。
もう一方の `origin` を別のポートに変えてください。
承認したプロジェクト設定の `[unified_origin]` か、グローバル設定の `[projects.<名前>.rewrite]` の、記述しているほうを変えます。

### URL を割り当てられない

```
WARN jiyu_core::state: not assigning a URL pid=4121 port=5173 full=every row of the name table is held by a running dev server; stop one you no longer use, and the next server to start gets its row
```

名前の記録の上限まで、開発サーバーが動いています。
使っていない開発サーバーを止めると、その行を次に起動したサーバーに割り当てます。

### ログを切り詰められない

```
WARN jiyu::daemon::rotate: rotating the daemon's log failed, so it keeps growing; check that the disk has room and that both files are yours err=... file=/Users/you/.local/state/jiyu/daemon.log previous=/Users/you/.local/state/jiyu/daemon.log.1
```

ログを `previous` へ移せなかったため、`file` が上限を超えて大きくなり続けます。
ディスクの空きと、二つのファイルの持ち主を確かめてください。

### 開けるファイルの上限を引き上げられない

```
WARN jiyu::daemon: the limit on open files could not be raised, so the daemon counts on only 256 err=... open_files=256
```

デーモンは起動時に、同時に開けるファイルの上限を 10240 まで引き上げます。
OS が許す上限がそれより低い場合は、その上限までです。
引き上げた値は、`open_files=` として起動時のログに残します。
開発サーバーへの接続は、この値の 4 分の 1 まで開きます。
ブラウザなどから受ける接続は、待ち受け一つにつき、この値の 32 分の 1 (10240 なら 320) まで受け持ちます。
これを超えた接続は、ほかの接続が一つ閉じるまで待ちます。
それを使い切ると、新しい要求は開発サーバーへの接続が一つ閉じるまで待ちます。

上限を引き上げられなかった場合は、この行が出ます。
このときデーモンは上限を 256 とみなし、開発サーバーへの接続は 64 までになります。

また、1 つの HTTP/2 接続で同時に開けるストリームは 32 までです。
ブラウザはこの数を守って待ちますが、それを守らずに開いた 33 本目からのストリームは `REFUSED_STREAM` で断ります。

## 何が起きたかを追う

デーモンが何をしたかは、次のコマンドで追うことができます。

```sh
jiyu logs -f
```

`jiyu logs` は、デーモンが書いたログを表示します。
既定では末尾の 200 行を表示し、`-n` で行数を変え、`-f` で続きを追います。
ログの実体は `~/.local/state/jiyu/daemon.log` です。
デーモンは launchd の下で動くため、ログはここに溜まります。
ログには色付けの制御文字を含めないため、`grep` での検索やファイルへの保存、不具合の報告にそのまま使えます。

記録しているのは、検知のイベント (URL の割り当てと停止、回収)、待ち受けの取得、設定の読み取りの失敗、通知の結果です。
プロキシが運べなかったリクエストと、開発サーバーがエラーで答えたリクエストも、そのつど一行ずつ出ます。

```
INFO jiyu_proxy::forward: GET /api/cart -> 404 from port 5173 host=main.shop.localhost ms=1.2
INFO jiyu_proxy::forward: GET / -> 503 from jiyu host=fix-cart.shop.localhost ms=0.1
```

`from port` に続くのは、答えた開発サーバーの待ち受けポートです。
worktree を並べていると、名前を取り違えることがあります。
どのサーバーが答えたかは、ここで確認してください。
プロジェクト設定の [`[forward]`](project-config.md#パスごとの転送先) で API へ送った要求には、`from https://dev-api.example.com` のように、答えた API の名前が出ます。
`from jiyu` は、要求が開発サーバーまで届かず、jiyu が代わりに答えたことを示します。
`[forward]` の API に届かなかったときは、その API の名前と理由が別の行に出ます。
`ms` は、ブラウザが待った時間です。

うまくいったリクエストも含めてすべてを確認するには、設定で有効にします。

```toml
[logs]
requests = true
max_size = "50 MB"
```

一つの画面の読み込みは百を超えるリクエストになるため、既定の 1 MB は読み込み 50 回ほどで埋まります。
すべてを記録する間は、上限もあわせて引き上げておいてください。

ヘッダーと本文は、ログに書きません。
`Cookie` や `Authorization` は、伏せるのではなく、行に入れません。
クエリ文字列も書かず、クエリがあったことだけを `?…` で示します。
ログイン後に戻る `code` や API のキーが、クエリに載るためです。

上流へ渡す `Origin` と `Referer` の差し替えを設定している場合は、差し替えが効いたことも記録に出ます。

```
INFO jiyu_proxy::forward: a rewrite changed what this request shows the upstream host=main.shop.localhost origin=https://main.shop.localhost -> http://localhost:1111 referer=https://main.shop.localhost/cart -> http://localhost:1111/
```

`origin` と `referer` は、左がブラウザが送った値、右が上流へ渡した値です。
片方だけを差し替えた場合、もう片方は `(kept)` と出ます。
ブラウザがそもそも送らなかったヘッダーは、`(not sent)` と出ます。
jiyu が、ブラウザの送っていないヘッダーを足すことはありません。
何も変わらなかったリクエストは書きません。

既定では、同じ変換を受けるリクエストのうち、最初の一つだけを書きます。
そのため、差し替えを設定していても普段のログは増えず、差し替えが効いていることは設定なしで確認できます。
一つ一つのリクエストについて確認したいときは、次の設定を入れてください。

```toml
[logs]
rewrites = true
```

`jiyu doctor` の `Origin rewrite` の行が、差し替えの対象のプロジェクトと、この設定の入れ方を示します。

ログが 1 MB を超えると、中身は `daemon.log.1` へ移り、`daemon.log` は空になります。
この上限は、設定で変更できます ([設定ファイル](configuration.md))。
