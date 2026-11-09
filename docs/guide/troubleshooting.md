# 状態の確かめ方と直し方

jiyu は、うまく動いていない状態を隠さない
うまく動いていない状態をこのガイドでは縮退と呼び、原因と直すためのコマンドとともに `jiyu ls` の先頭に常に表示する

## 状態を確かめる

```sh
jiyu ls
```

`jiyu ls` は、先頭に縮退と直すためのコマンドを表示し、続けて稼働中の開発サーバーを URL、リポジトリ名とブランチ名、ポート、PID とともに一覧にする
再承認が必要なプロジェクト、ブランチの食い違い、名前の連番の対応なども、あわせてここに出る
`--json` を付けると同じ内容を機械で読める形で出力する

`jiyu watch` は、URL の割り当てと撤去、縮退の発生と解消を起きた順に追って表示する

より詳しく調べるときは `jiyu doctor` を使う
信頼ストアへの登録、名前解決、標準ポート、デーモンの稼働、シェルの設定、デスクトップ通知の許可などを項目ごとに診断し、縮退している項目と直す手順を示す

## 直す

```sh
jiyu doctor --fix
```

`--fix` は、壊れている項目だけを説明したうえで直し、必要な認可だけを求める
OS のアップデートで証明書の信頼や名前解決が外れた場合も、`jiyu init` をやり直す必要はない

以前は動いていたものが動かなくなったとき、jiyu は気付いた時点でデスクトップ通知を一度だけ出し、`jiyu doctor --fix` を示す
`jiyu init` で利用者が断った項目と、`jiyu untrust` で外した信頼は故障として扱わず、通知もしない
`--fix` も、断った項目は明示的な確認なしには変えない

OS の認可ダイアログが出るのは、利用者が `jiyu init`、`jiyu trust`、`jiyu untrust`、`jiyu doctor --fix`、`jiyu uninstall` を実行した直後だけである
常駐デーモンが自分から認可を求めることはない

## URL が届かない

開発サーバーを起動したのに URL が届かない場合は、`jiyu ls --all` で理由を確かめる

```sh
jiyu ls --all
```

`--all` は、停止中として保持している URL に加えて、検知したが URL を割り当てなかったプロセスとその理由を示す
無視リストに該当した、HTTP として応答しなかった、Docker 由来だった、デバッガのポートだった、開発サーバーだと見分けられなかった、などが理由として出る
Docker 由来のポートは既定で対象外であり、下で述べる `jiyu register <port>` で結び付けたものだけが対象になる

jiyu が開発サーバーとみなすのは、登録したコマンドで起動したものだけである
`pnpm dev`、`npm run dev`、`vp run dev`、`cargo run` などの定番のコマンドは、preset として最初から登録してある
`jiyu ls --all` は、登録と一致しなかったプロセスと、その祖先のコマンドラインを示す
それ以外のコマンドで起動する場合は、そのコマンドを設定の `dev_commands` に登録するか、`jiyu run -- <command>` で起動する

テストの実行中に立つサーバー（`cargo test` や `pnpm test` の下で立つもの）は、登録したコマンドと一致しないため、URL は割り当たらない

開発サーバーによっては、起動したコマンドラインが読めないことがある
Puma（Rails の既定）、Unicorn、Sidekiq、gunicorn は、起動時に自分のプロセスのタイトルを書き換える
macOS ではこの書き換えがコマンドラインごと消してしまうため、登録できるコマンドが残らない
`jiyu ls --all` は「何を起動したか名乗らない」と、そのプロセスが名乗っているタイトルを示す

この場合は `jiyu run -- <command>` で起動する
`jiyu run` はプロセスの外にも印を残すため、タイトルを書き換える開発サーバーにも届く（[ADR 0025](../adr/0025-run-marks-outside-the-process.md)）

コマンドからは見分けられない場合もある
Docker が公開したポート、別の利用者の権限で動くプロセス、仮想マシンやリモートから転送しているポートがそれにあたる
この場合は、そのディレクトリで `jiyu register <port>` を実行してポートを結び付ける
結び付けたポートは、何が起動したかによらず、待ち受けていれば URL を得る（[ADR 0024](../adr/0024-registered-ports.md)）

一覧にも出てこない場合は、検知そのものができていない
`jiyu doctor` がその原因を示す

## 開発サーバーがアクセスを拒否した

フレームワークによっては、ホスト名の検証などでプロキシ経由のアクセスを既定で拒否する
jiyu はこの拒否を検出すると、拒否の応答の代わりに案内ページを表示し、プロジェクトのどのファイルにどう書き足せばよいかを、そのまま適用できる差分で示す
同じ差分は `jiyu doctor` にも出る

jiyu がプロジェクトのファイルを書き換えることはない
差分を適用するかどうかは利用者が決める

## 標準ポートを使えない

ほかのプロセスが 80 番や 443 番を使っている場合などは、jiyu は別のポートで待ち受けてデーモンとしては動き続ける
ただし、ポート番号のない URL をその別のポートへ届ける手立てはないため、この間 jiyu は URL を渡さない

新しい URL を割り当てず、ブラウザでも開かず、通知も出さない
ポート番号の付いた URL を代わりに渡すこともしない
`jiyu ls` の先頭と `jiyu doctor` が、URL を渡せないことと、その理由と、何が 80 番と 443 番を使っているかを示す
`jiyu url` と `jiyu open` も同じ理由を返して失敗する

すでに割り当てた名前は消えない
標準ポートが空けば、同じ名前のまま割り当てが再開する

ポートを空けたあとに打つコマンドはない
jiyu は数十秒のあいだ空いたままであることを確かめてから、自分で標準ポートを取り直す

このとき常駐デーモンは入れ替わる
ソケットを開くのは launchd であり、launchd がそれを bind するのはジョブを読み込むときだけなので、取り直しには読み込み直しが要る（[ADR 0006](../adr/0006-standard-ports.md)）
失われる接続はない
標準ポートを持たない jiyu は URL を一つも渡しておらず、プロキシは何も運んでいないためである

待たずにいますぐ取り直させたいときは `jiyu doctor --fix` を実行する

## 専用のブラウザが使えない

[`jiyu browser`](commands.md#jiyu-browser-url) で開く専用のブラウザは、HTTPS をすべてデーモンの 8481 番のポートへ送る
ほかのプロセスがこのポートを使っていると、デーモンはそこで待ち受けられず、インターセプトは働かない

`jiyu doctor` の `Interception` の行が、そのポートを使っているプロセスの PID とプロセス名を示す
そのプロセスを止めれば、デーモンは数秒のうちに自分でポートを取り直す
デーモンを起動し直す必要はない
ほかの利用者のプロセスであれば、管理者がそれを調べるコマンドを示す

承認済みのプロジェクト設定が [`intercept`](project-config.md#インターセプトの対象) を書いている間は、この状態を `jiyu ls` の先頭にも示す
書いていない間は、インターセプトするものがなく失うものもないため、`jiyu doctor` にだけ示す（[ADR 0042](../adr/0042-interception-port-as-a-degradation.md)）

## 名前が解決できない

ほとんどの環境では追加の設定なしで `.localhost` の名前が解決される
解決できない環境では `jiyu init` の補助設定で対処する

`jiyu doctor` の `Name resolution` の行が、いまどちらなのかを示す

```
✗ Name resolution  *.localhost does not resolve to loopback; Safari, curl, and SSR cannot reach jiyu's names; /etc/resolver/localhost would send them to jiyu's own DNS
  fix: jiyu doctor --fix
```

`jiyu doctor --fix` は `/etc/resolver/localhost` を置き、デーモンを起動し直す
このファイルは `.localhost` で終わる名前の問い合わせだけを jiyu の DNS（`127.0.0.1` の 8453 番）へ送り、jiyu はそれをループバックのアドレスで答える
ほかの名前は拒否し、どこへも転送しない（[ADR 0003](../adr/0003-name-resolution.md)）
書き込みに sudo のパスワードが要るのは最初の一度だけである

ファイルは置いてあるのに解決しない場合は、jiyu の DNS が上がっていない
デーモンはこのファイルを起動時に読むため、ファイルより先に起動していると気付かない
この場合も `jiyu doctor` がそう述べ、`jiyu doctor --fix` が起動し直す

Linux には `/etc/resolver` に当たる仕組みがない
systemd-resolved のある環境なら追加の設定は要らない

どちらも使えない場合の最終手段は、`jiyu hosts add` で名前を一つずつ `/etc/hosts` に書き込むことである（[コマンド一覧](commands.md#診断と修復)）
Linux で解決できないときと、`/etc/resolver/localhost` を断ったときに、`jiyu doctor` がこれを示す
書き込むたびに sudo のパスワードが要り、あとから割り当てた名前はもう一度実行するまで解決しない
足りない名前は、`jiyu doctor` と `jiyu ls` の `name resolution` の行が挙げる

```
✗ Name resolution  *.localhost does not resolve to loopback by itself, and /etc/hosts has jiyu's names but not fix.shop.localhost, which Safari, curl, and SSR cannot reach; `jiyu hosts add` writes them
```

`jiyu hosts remove` と `jiyu uninstall` は、jiyu が書き込んだ行だけを取り除く

## 設定した TLD にならない

設定の `tld` を変えても、Root CA を作り直すまで URL は元の TLD のままである（[設定ファイル](configuration.md)）
`jiyu doctor` の `TLD` の行がそのことを示す

```
✗ TLD              the config asks for .test, but jiyu's CA vouches only for .localhost, so every URL still ends in .localhost; `--fix` makes a CA for .test, trusts it and restarts the daemon, and the names jiyu has given out move to .test
  fix: jiyu doctor --fix
```

`.test` と `.internal` はどのブラウザも自分では解決しないため、同じ実行で `Name resolution` の行も直す

## プロキシが設定されている

`HTTPS_PROXY` などが設定された環境では、curl、Bun、Python は jiyu の名前もプロキシへ送る
プロキシはこの名前を知らないため、開発サーバーには届かない

jiyu は、シェルのフック、`jiyu run`、`jiyu ca-env` の三つの経路で `NO_PROXY` と `no_proxy` に `.localhost` を足す（[ADR 0026](../adr/0026-proxy-bypass-for-jiyus-tld.md)）
すでにある除外リストは置き換えない
フックを入れているなら、新しく開いたシェルではそのまま届く

この経路の外から起動したクライアントは、渡された環境をそのまま使う
その場合は `jiyu doctor` の `Clients` の行がプロキシを理由として示す

```
✗ Clients          curl, bun, python3 send https://jiyu-doctor.localhost to the proxy instead of opening it
  curl: curl: (7) Failed to connect to 127.0.0.1 port 9 after 0 ms: Couldn't connect to server
  HTTPS_PROXY is http://127.0.0.1:9 and `.localhost` is not in NO_PROXY here, so curl, bun, python3 hand jiyu's names to the proxy instead of to the dev server
```

いまのシェルだけを直すなら `eval "$(jiyu ca-env)"`、一つのコマンドだけなら `jiyu run -- <command>` を使う

OS 自身のプロキシ設定（システム設定のプロキシ）は jiyu が書き換えない
ブラウザについては、Chromium が `*.localhost` を暗黙に除外するため既定の TLD なら影響を受けないと考えられるが、実機では確かめていない

## デーモンにつながらない

デーモンにつながらないことは、`jiyu doctor` ではなく `jiyu ls`、`jiyu url`、`jiyu watch` で知ることになる
そのため、この三つがつながらなかったときは、つながらない理由と `jiyu doctor --fix` をその場で示す

```
$ jiyu url
Error: The daemon started 3 times in 20 seconds and launchd has stopped restarting it; `jiyu logs` has what it wrote before each. `jiyu doctor --fix` starts it again.

Caused by:
    0: connecting to the jiyu daemon at /Users/you/.local/state/jiyu/run/jiyu.sock
    1: No such file or directory (os error 2)
```

示す状態は三つあり、直し方が違う
繰り返し落ちて launchd が起動をやめた状態、`jiyu init` をまだ済ませておらず自動起動を登録していない状態、登録はあるのに launchd がその job を持っていない状態である
どれでもない場合（job はあってソケットが答えないなど）は、そのことを示したうえで `jiyu doctor --fix` に案内する

この判定は、起動時刻の記録を読み、自動起動の plist を確かめ、それでも決まらなければ `launchctl` に尋ねる
デーモンが答えた場合は何も読まない

デーモンが異常終了した場合は自動で再起動し、割り当てた URL と承認の記録は失われない
再起動までは 10 秒ほど空く

異常終了が短時間に繰り返された場合は、再起動を止める
具体的には、1 分のあいだに 3 回目の起動になったデーモンは、何も立ち上げずにそのまま終了する
起動した時刻は `~/.local/state/jiyu/starts.json` に記録してあり、これを見て判断する

止まったことは `jiyu doctor` の `Daemon` の行に出る

```
✗ Daemon           crashing: 3 starts in 24 seconds, the last 2 minutes ago; launchd is no longer restarting it
  `jiyu logs` has what it wrote before each of them
  fix: jiyu doctor --fix
```

起動していないことと、繰り返し落ちていることは別の状態であり、直し方も違うため、行を分けて示す
落ちた原因そのものは `jiyu logs` に出る

```sh
jiyu logs
```

直したうえで動かし直すには `jiyu daemon start` を使う
`jiyu doctor --fix` でも同じことができる
どちらも記録した起動時刻を消してから起動するため、前の周回の回数は持ち越さない

自動起動の登録はこのときも解除されない
次のログインでも起動するが、原因が直っていなければ 3 回目でまた止まる

デーモンを手で止めるには `jiyu daemon stop` を使う
自動起動の登録は解除されず、次のログイン時に再び起動する

## 何が起きたかを追う

```sh
jiyu logs -f
```

`jiyu logs` は、デーモンが書いたものを表示する
既定では末尾 200 行、`-n` で行数を変え、`-f` で続きを追う
実体は `~/.local/state/jiyu/daemon.log` で、デーモンは launchd の下で動くためここに溜まる

記録しているのは、検知のイベント（URL の割り当てと停止、回収）、待ち受けの取得、設定の読み取りの失敗、通知の結果である
プロキシが運べなかったリクエストと、開発サーバーがエラーで答えたリクエストも、そのつど一行ずつ出る

```
INFO jiyu_proxy::forward: GET /api/cart -> 404 from port 5173 host=main.shop.localhost ms=1.2
INFO jiyu_proxy::forward: GET / -> 503 from jiyu host=fix-cart.shop.localhost ms=0.1
```

`from port` に続くのは、答えた開発サーバーの待ち受けポートである
worktree を並べていると名前を取り違えることがあるため、どのサーバーが答えたかはここで確かめる
プロジェクト設定の [`[forward]`](project-config.md#パスごとの転送先) で API へ送った要求は、`from https://dev-api.example.com` のように答えた API の名前が出る
`from jiyu` は、開発サーバーまで届かず jiyu が代わりに答えたことを示す
`[forward]` の API に届かなかったときは、その API の名前と理由が別の行に出る
`ms` はブラウザが待った時間である

うまくいったリクエストも含めて全部を見るには、設定で有効にする

```toml
[logs]
requests = true
max_size = "50 MB"
```

一つの画面の読み込みが百を超えるリクエストになるため、既定の 1 MB は読み込み 50 回ほどで埋まる
全部を記録する間は、上限もあわせて引き上げておく

ヘッダーと本文はログに書かない
`Cookie` や `Authorization` を伏せるのではなく、行に入れない
クエリ文字列も書かず、あったことだけを `?…` で示す
ログイン後に戻る `code` や API のキーがそこに載るためである

上流へ渡す `Origin` と `Referer` の差し替えを設定している場合は、差し替えが効いたことも記録に出る

```
INFO jiyu_proxy::forward: a rewrite changed what this request shows the upstream host=main.shop.localhost origin=https://main.shop.localhost -> http://localhost:1111 referer=https://main.shop.localhost/cart -> http://localhost:1111/
```

`origin` と `referer` は、左がブラウザが送った値、右が上流へ渡した値である
片方だけを差し替えた場合、もう片方は `(kept)` と出る
ブラウザがそもそも送らなかったヘッダーは `(not sent)` と出る（jiyu が送っていないヘッダーを足すことはない）
何も変わらなかったリクエストは書かない

既定では、同じ変換を受けるリクエストのうち最初の一つだけを書く
差し替えを設定していても普段のログは増えず、差し替えが効いていることは設定なしで確かめられる
一つ一つのリクエストについて見たいときは、次を入れる

```toml
[logs]
rewrites = true
```

`jiyu doctor` の `Origin rewrite` の行が、差し替えの対象のプロジェクトと、この設定の入れ方を示す
ログが 1 MB を超えると、中身は `daemon.log.1` へ移り、`daemon.log` は空になる
この上限は設定で変えられる（[設定ファイル](configuration.md)）
