# 実機検証の記録（2026-09-19）

[実機で検証すべき残課題](open-questions.md)のうち、手元の macOS で検証できたものの方法と結果を記録する
OS の信頼ストア、launchd、`/etc` 以下には手を加えず、いずれも一時ディレクトリの中で完結させた

## 環境

- macOS 27.0（ビルド 26A428）、Apple Silicon
- zsh 5.9、bash 3.2.57（macOS 同梱）、fish 4.9.3
- Node.js 26.9.0、Bun 1.4.2、Deno 2.9.6、Go 1.26.7
- LibreSSL 3.3.6（macOS 同梱の `openssl`）
- Claude Code 2.1.272

## 名前制約つきの CA

### 検証用の CA

Root CA と中間 CA の双方に、ADR 0015 と同じ範囲の名前制約（DNS 名 `localhost` と `local`、IP アドレス `127.0.0.0/8` と `192.168.0.0/16`）を付けて生成した
中間 CA で、範囲内の名前（`web.shop.main.localhost`）と範囲外の名前（`example.com`）のリーフを署名した
Root CA にだけ制約を付け、中間 CA には付けない組も別に作った

### macOS の信頼評価

`security verify-cert` に Root CA をアンカーとして渡し（`-r`）、SSL ポリシーとホスト名を指定して評価した
信頼ストアには登録していない

- 範囲外のリーフは、中間 CA にも制約がある場合、Root CA だけに制約がある場合のいずれも「Certificate violates name constraints placed on issuing CA」で拒否された
- 範囲内のリーフは名前制約の誤りを出さなかった
- アンカーを `-r` で渡す評価では、どのリーフも CT（証明書の透明性）の SCT 不足を併せて報告した
  信頼ストアに登録したアンカーでも同じく CT を要求されるかは、この方法では確かめられない

### ランタイム

Node.js と Bun は、`NODE_EXTRA_CA_CERTS` で Root CA を渡したとき、範囲外のリーフを拒否した
Root CA だけに制約がある組でも同じく拒否した
Node.js は OpenSSL の誤り 47（permitted subtree violation）に対応する名前を持たず、`authorizationError` は `UNSPECIFIED` になる
同じ接続を `openssl s_client` で検証すると、誤り 47 が報告される

Chrome と Firefox は未検証である
Chrome は macOS では信頼ストアのアンカーだけを使うため、信頼ストアへの登録なしには検証できなかった
Firefox は手元に導入されていない

## ワイルドカード証明書の照合（macOS）

同じく `security verify-cert` で、ホスト名の照合だけを確かめた

- `*.main.localhost` は `web.main.localhost` に一致した
- `*.main.localhost` は `a.web.main.localhost` に一致しなかった
- `*.localhost` は `shop.localhost` に一致しなかった

ワイルドカードは左端の 1 ラベルにしか一致せず、`*.localhost` は受理されないという ADR 0004 のコード解釈と一致する
Safari を含む実ブラウザでの表示は確かめていない

## SSR ランタイムの CA 環境変数

Node.js の HTTPS サーバーを `127.0.0.1` で起動し、上の範囲内のリーフを提示させて、各ランタイムから `https://web.shop.main.localhost:<port>/` と `https://example.com/` を取得した

- Node.js 26.9.0 は `NODE_EXTRA_CA_CERTS` だけで、組み込みの `fetch` と `https` の双方が成功した
- Bun 1.4.2 も `NODE_EXTRA_CA_CERTS` だけで、`fetch` と `https` の双方が成功した
- Deno 2.9.6 は `DENO_CERT` だけで成功し、公開サイトの取得も失敗しなかった
- Go 1.26.7 は macOS で `SSL_CERT_FILE` を無視した
  Root CA だけを渡しても、システムの CA と連結したバンドルを渡しても、ローカルの取得は失敗し、公開サイトの取得は成功した
  macOS の Go 1.27 未満では、信頼ストアへの登録が唯一の経路になる

Python は権限の都合でこのセッションから実行できず、未検証である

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

通知の許可の要求、通知の表示、クリックの受け取りは、画面上の操作を要するため検証していない

## 名前解決（macOS 27）

`/etc/resolver` は存在せず、`/etc/hosts` にも該当の記述はない状態で、`dscacheutil` と Node.js の `dns.lookup` が `shop.localhost`、`web.shop.main.localhost`、`a.b.c.d.localhost` をいずれも `::1` と `127.0.0.1` に解決した
返る順序は `::1` が先だった

## 検証できなかったもの

- launchd のソケット渡しで 127.0.0.1 の 80 番を sudo なしに取得できるか
  `launchctl bootstrap` によるユーザーのエージェントの一時登録が、このセッションの権限の方針で拒否された
- Safari での `http://*.localhost` の isSecureContext
  Safari の自動操作には利用者による設定の変更が要る
- macOS 15 の `/etc/resolver/localhost`、Linux の bind と Avahi、LAN 上の別端末
  該当する環境が手元にない
