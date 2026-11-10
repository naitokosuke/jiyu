# 実機検証の記録（2026-09-19）

jiyu の決定の前提のうち、手元の macOS で確かめられたものの方法と結果を記録する
OS の信頼ストア、launchd、`/etc` 以下には手を加えず、いずれも一時ディレクトリの中で完結させた

## 環境

- macOS 27.0（ビルド 26A428）、Apple Silicon
- zsh 5.9、bash 3.2.57（macOS 同梱）、fish 4.9.3
- Node.js 26.9.0、Bun 1.4.2、Deno 2.9.6、Go 1.26.7
- LibreSSL 3.3.6（macOS 同梱の `openssl`）
- Claude Code 2.1.272

## 名前制約つきの CA

### 検証用の CA

Root CA と中間 CA の双方に、ADR 0015 と同じ範囲の名前制約（DNS 名 `localhost` と `local`、IP アドレス `127.0.0.0/8` と `::1`）を付けて生成した
中間 CA で、範囲内の名前（`api.main.shop.localhost`）と範囲外の名前（`example.com`）のリーフを署名した
Root CA にだけ制約を付け、中間 CA には付けない組も別に作った

### macOS の信頼評価

`security verify-cert` に Root CA をアンカーとして渡し（`-r`）、SSL ポリシーとホスト名を指定して評価した
信頼ストアには登録していない

- 範囲外のリーフは、中間 CA にも制約がある場合、Root CA だけに制約がある場合のいずれも「Certificate violates name constraints placed on issuing CA」で拒否された
- 範囲内のリーフは名前制約の誤りを出さなかった
- アンカーを `-r` で渡す評価では、どのリーフも CT（証明書の透明性）の SCT 不足を併せて報告した
  Apple が公開している CT の方針は、Apple のルート証明書プログラムに含まれる CA が発行した証明書を対象としており、利用者が信頼ストアに加えた CA は対象外である
  mkcert など、手元の CA を信頼ストアに加えて SCT なしのリーフを使うツールが macOS で広く使われていることも、これと整合する

### ランタイム

Node.js と Bun は、`NODE_EXTRA_CA_CERTS` で Root CA を渡したとき、範囲外のリーフを拒否した
Root CA だけに制約がある組でも同じく拒否した
Node.js は OpenSSL の誤り 47（permitted subtree violation）に対応する名前を持たず、`authorizationError` は `UNSPECIFIED` になる
同じ接続を `openssl s_client` で検証すると、誤り 47 が報告される

### ブラウザの検証器（ソース）

Chrome は macOS では信頼ストアのアンカーだけを使うため、信頼ストアへの登録なしには実機で確かめられない
Firefox 156 は、この作業環境の制約の下では起動しなかった
そのため、両者の証明書の検証器のソースを読んで確かめた

- Firefox の mozilla::pkix（NSS 3.112.5 の `lib/mozpkix/lib/pkixbuild.cpp` と `pkixnames.cpp`）は、発行者の候補ごとにその名前制約を確かめ、制約を下にあるすべての証明書に適用する
  信頼アンカーも同じ経路で確かめられ、例外にならない
- Chrome の検証器（BoringSSL の `pki/verify_certificate_chain.cc`）は、中間 CA の名前制約を常に適用する
  信頼アンカーの名前制約は、信頼の設定で `enforce_anchor_constraints` が有効な場合にだけ適用する

jiyu はリーフを名前制約つきの中間 CA で署名するため、どちらのブラウザでも範囲外の名前の証明書は検証に失敗する（ADR 0015）

## ワイルドカード証明書の照合（macOS）

同じく `security verify-cert` で、ホスト名の照合だけを確かめた

- `*.shop.localhost` は `fix-cart.shop.localhost` に一致した
- `*.shop.localhost` は `api.main.shop.localhost` に一致しなかった
- `*.localhost` は `shop.localhost` に一致しなかった

ワイルドカードは左端の 1 ラベルにしか一致せず、`*.localhost` は受理されないという ADR 0004 のコード解釈と一致する

## SSR ランタイムの CA 環境変数

Node.js の HTTPS サーバーを `127.0.0.1` で起動し、上の範囲内のリーフを提示させて、各ランタイムから `https://api.main.shop.localhost:<port>/` を取得した
Deno と Go では、同じ設定のまま公開サイト（`https://example.com/`）も取得した

- Node.js 26.9.0 は `NODE_EXTRA_CA_CERTS` だけで、組み込みの `fetch` と `https` の双方が成功した
- Bun 1.4.2 も `NODE_EXTRA_CA_CERTS` だけで、`fetch` と `https` の双方が成功した
- Deno 2.9.6 は `DENO_CERT` だけで成功し、公開サイトの取得も失敗しなかった
- Go 1.26.7 は macOS で `SSL_CERT_FILE` を無視した
  Root CA だけを渡しても、システムの CA と連結したバンドルを渡しても、ローカルの取得は失敗し、公開サイトの取得は成功した
  macOS の Go 1.27 未満では、信頼ストアへの登録が唯一の経路になる

Python はこの作業環境では実行が許可されず、確かめていない

実装後に、jiyu が割り当てた URL（Python の開発サーバー）へ、各ランタイムから `jiyu run` の有無で取得した

- Node.js と Bun は、`jiyu run` なしでは `UNABLE_TO_GET_ISSUER_CERT_LOCALLY` で失敗し、`jiyu run` ありでは成功した
- macOS 付属の Python 3.9 と Ruby 2.6 は、`jiyu run` なしでも成功した
  jiyu の Root CA を System キーチェーンで信頼済みの状態であり、キーチェーンの信頼を参照していると考えられる
- `jiyu run` の連結バンドル（キーチェーンから取った 167 個の証明書と jiyu の Root CA）を `SSL_CERT_FILE` に渡した Python は、公開サイトの取得にも成功した
- 生成したフックを読み込んだ `zsh -c` は、URL を割り当てたリポジトリの中で両方の型の変数を設定し、`cd /tmp` のあとは置換型だけを外した

フックは作業ディレクトリを物理パスで比べる
デーモンが記録するプロセスの作業ディレクトリは物理パスであり、macOS の `/var` のようにシンボリックリンクを含む論理パスとは一致しないためである

home-manager は `~/.zshenv` を Nix ストアへのシンボリックリンクとして置いていた
このファイルに追記すると、読み取り専用のストアへの書き込みで失敗するか、管理元の設定と食い違う
jiyu はシンボリックリンクの設定ファイルには書き込まず、追記する一行を示して管理元の設定へ加えるよう案内する

## 非対話のシェルと AI コーディングエージェント

Claude Code 2.1.272 は、コマンドを `/bin/zsh -c` で実行し、その先頭で対話シェルから取った snapshot を読み込む
このシェルでは `rcs` と `globalrcs` が有効で、`~/.zshenv` が読まれる
一方、`precmd_functions` と `chpwd_functions` は空で、`.zshrc` で登録したフックは存在しない
snapshot が書き出す環境変数は `PATH` だけだった

一時的な `ZDOTDIR` を用意し、`.zshenv` に作業ディレクトリを判定する関数を置いて `chpwd` フックにも登録した

- `zsh -c` をプロジェクトのディレクトリで起動すると、変数が設定された
- 別のディレクトリで起動し、コマンドの中で `cd` した場合も、`chpwd` フックによって変数が設定された
- `zsh -l -c` でも同じだった
- 設定された変数は、子プロセスの Node.js と `sh -c` に引き継がれた

fish は `config.fish` に `--on-variable PWD` の関数を置くと、`fish -c` の中の `cd` でも変数が設定され、子プロセスに引き継がれた

bash の非対話シェルは、`BASH_ENV` が指定されていなければ何も読まず、変数は設定されなかった
`BASH_ENV` を指定した場合は設定された

## デスクトップ通知の app bundle

UNUserNotificationCenter を呼ぶだけの Swift のプログラムを作り、次の三通りで実行した

- bundle に入れずに実行すると、`bundleProxyForCurrentProcess is nil` の例外で異常終了した
- ad hoc 署名した最小の bundle に実行ファイルをコピーして入れ、その実行ファイルを直接起動すると、bundle の識別子を得て、通知の許可状態（未決定）を取得できた
  LaunchServices への登録も `open` による起動も要らなかった
- bundle の実行ファイルをシンボリックリンクにすると、`codesign` が「main executable must be a regular file」として署名を拒否した
- ハードリンクにすると署名はできたが、署名後の実行ファイルは別の inode に置き換わり、元のファイルは変わらなかった

実装後に、jiyu 自身の bundle（`~/.local/share/jiyu/jiyu.app`）で、画面上の操作を含めて次を確かめた

- bundle の実行ファイルから許可を要求すると、macOS の確認が表示され、許可できた
  ただし `requestAuthorizationWithOptions` の完了は、確認への応答を待たずに「Notifications are not allowed for this application」のエラーを返した
  許可の状態は要求の後に読み直して判断する
- LaunchAgent から起動した bundle のデーモンが出した通知は、送信元が jiyu として表示された
- 通知のクリックは、デーモンが main スレッドで main dispatch queue を回した状態で、通知センターの delegate に届き、NSPasteboard への書き込みで URL をコピーできた
- 割り当てから通知の表示までは約 1 秒だった（同時の割り当てをまとめる待ち時間を含む）

同じ検証の中で、macOS 付属の `python3` の本体が `Python3.framework` の中の `Python.app` であり、アプリケーションとして除外されていたことが分かった
framework の中の `.app` は除外しないようにした

## 名前解決（macOS 27）

`/etc/resolver` は存在せず、`/etc/hosts` にも該当の記述はない状態で、`dscacheutil` と Node.js の `dns.lookup` が `shop.localhost`、`fix-cart.shop.localhost`、`api.main.shop.localhost`、`a.b.c.d.localhost` をいずれも `::1` と `127.0.0.1` に解決した
`dscacheutil` は `::1` を先に返し、Node.js の `dns.lookup` は `127.0.0.1` を先に返したことがあり、順序は呼び出し方によって異なった

2026-11-10 に macOS 27.2 で、利用者が `jiyu hosts add` を実行した
jiyu は `*.localhost` がすでにループバックへ解決されることを示し、管理者の認可を求めず、`/etc/hosts` に何も書かなかった
ほかの経路で名前が解決できる環境では何も登録しないという決定（[jiyu hosts add / remove](../requirements.md#jiyu-hosts-add--remove)）のとおりである
実際の `/etc/hosts` に書いて解決するところまでは、解決しないマシンでの確認として残る

## launchd のソケット渡しでの標準ポート（macOS 27）

`tools/probes/launchd-socket.sh` を利用者が自分の端末で実行した
スクリプトは、`Sockets` で `127.0.0.1` の指定のポートを受け取る一時的な LaunchAgent を `launchctl bootstrap gui/$UID` で登録し、curl で応答を確かめてから登録を外す

80 番と 443 番のどちらも、sudo なしに launchd が bind したソケットをエージェントが受け取り、curl に応答した
非 root の `lsof` にはどちらのポートの待ち受けも表示されなかった
ソケットを持つのが root の launchd であるためと考えられる

続けて `jiyu init` で、`127.0.0.1` と `::1` の 80 番と 443 番を `Sockets` に持つ LaunchAgent を登録した
launchd は IPv4 だけへのフォールバックなしに登録を受け付け、デーモンがソケットを受け取った
macOS 同梱の curl で次を確かめた

- `http://nothing.localhost/x` は `307` で `https://nothing.localhost/x` へ転送された
- `https://nothing.localhost/` は `-6` と `-4` のどちらでも `404`（割り当てのない名前）を返し、証明書の検証も通った
  System キーチェーンに登録した jiyu の Root を、macOS の curl も信頼している

## 拡張機能を本物のブラウザで（2026-11-10）

macOS 27.2（ビルド 26B123）と Google Chrome 157.0.8103.51 で、利用者が自分の端末で `cargo xtask probe` を実行した
承認の質問には利用者が答え、ほかの操作は probe と `jiyu browser` が行った

二つの Worktree（`main-2.jiyu-probe.localhost` と `fix-3.jiyu-probe.localhost`）のどちらでも、次がすべて成り立った

- `[forward]` で jiyu が転送した `/api` への要求に、API は `Origin: http://localhost:3000` と、前を統一 Origin に替えた `Referer` を受け取った
- API が `Domain=localhost` で付けたクッキーは、その Worktree の名前のクッキーとして保たれ、その Worktree からの要求にだけ戻った
- 専用のブラウザから `https://httpbin.org/anything` を呼ぶと、jiyu がインターセプトして `Origin: http://localhost:3000` で届け、ページは応答を読めた
- 二つの Worktree がほぼ同時にログインを始め、認証サービスが統一 Origin へ返した応答は、`state` によってそれぞれ始めた Worktree へ戻った
- 実行の前後で、キーチェーンの証明書は一枚も増えなかった

インターセプト用の証明書を Chrome が警告なしに受け入れたため、起動時の引数で鍵を指定する方式（[ADR 0039](../adr/0039-chromium-profile-for-interception.md)）は実機の Chrome で働く
ふだんのブラウザで開いたページから httpbin.org への要求は jiyu を通らず、インターセプトは専用のブラウザの中に限られた

途中で見つけた穴は、どれも probe の側にあり、jiyu の振る舞いは設計どおりだった

- PATH に無い jiyu を見つけられず、二つの開発サーバーが同じポートを選んで片方が起動しなかった（#280）
- 偽の認証サービスが、ログインでない要求もログインとして数えた（#282）
- probe が消した Worktree を jiyu が忘れ、次の実行で新しい URL としてふだんのブラウザに開き、そこでもページのスクリプトが走った（#284）

## 検証できなかったもの

次の事項はここでは確かめられなかった
いずれも結果ごとの決定を[実装時に確認する事項](implementation-checks.md)に定めてある

- macOS 15 の `/etc/resolver/localhost` と Linux の Avahi（該当する環境がない）

Python の CA 環境変数は、この時点では実行が許可されず、実装後に確かめた（[SSR ランタイムの CA 環境変数](#ssr-ランタイムの-ca-環境変数)）
