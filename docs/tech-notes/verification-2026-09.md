# 実機検証の記録（2026-09-19）

このノートは、jiyu の決定の前提のうち、手元の macOS で確かめられたものについて、方法と結果を記録したものです。
OS の信頼ストア、launchd、`/etc` 以下には手を加えず、いずれの検証も一時ディレクトリの中で完結させました。

## 環境

* macOS 27.0 (ビルド 26A428)、Apple Silicon
* zsh 5.9、bash 3.2.57 (macOS 同梱)、fish 4.9.3
* Node.js 26.9.0、Bun 1.4.2、Deno 2.9.6、Go 1.26.7
* LibreSSL 3.3.6 (macOS 同梱の `openssl`)
* Claude Code 2.1.272

## 名前制約つきの CA

### 検証用の CA

Root CA と中間 CA の両方に、ADR 0015 と同じ範囲の名前制約を付けて生成しました。
範囲は、DNS 名の `localhost` と `local`、IP アドレスの `127.0.0.0/8` と `::1` です。
中間 CA で、範囲内の名前 (`api.main.shop.localhost`) と範囲外の名前 (`example.com`) のリーフに署名しました。
Root CA にだけ制約を付け、中間 CA には付けない組も、別に作成しました。

### macOS の信頼評価

`security verify-cert` に Root CA をアンカーとして渡し (`-r`)、SSL ポリシーとホスト名を指定して評価しました。
信頼ストアには登録していません。

* 範囲外のリーフは、中間 CA にも制約がある場合と、Root CA だけに制約がある場合のどちらでも、「Certificate violates name constraints placed on issuing CA」で拒否されました。
* 範囲内のリーフは、名前制約のエラーを出しませんでした。
* アンカーを `-r` で渡す評価では、どのリーフも CT (証明書の透明性) の SCT の不足を併せて報告しました。

SCT の不足は、jiyu の CA には当てはまらないと考えられます。
Apple が公開している CT の方針は、Apple のルート証明書プログラムに含まれる CA が発行した証明書を対象としており、利用者が信頼ストアに加えた CA は対象外です。
mkcert のように、手元の CA を信頼ストアに加えて SCT の無いリーフを使用するツールが macOS で広く使われていることも、これと整合します。

### ランタイム

Node.js と Bun は、`NODE_EXTRA_CA_CERTS` で Root CA を渡したとき、範囲外のリーフを拒否しました。
Root CA だけに制約がある組でも、同じく拒否しました。
Node.js は OpenSSL のエラー 47 (permitted subtree violation) に対応する名前を持たないため、`authorizationError` は `UNSPECIFIED` になります。
同じ接続を `openssl s_client` で検証すると、エラー 47 が報告されます。

### ブラウザの検証器（ソース）

Chrome と Firefox は、実機では確かめられませんでした。
Chrome は macOS では信頼ストアのアンカーだけを使用するため、信頼ストアに登録しないと確かめられません。
Firefox 156 は、この作業環境の制約の下では起動しませんでした。
そのため、両者の証明書の検証器のソースを読んで確かめました。

* Firefox の mozilla::pkix (NSS 3.112.5 の `lib/mozpkix/lib/pkixbuild.cpp` と `pkixnames.cpp`) は、発行者の候補ごとにその名前制約を確かめ、制約を下にあるすべての証明書に適用します。信頼アンカーも同じ経路で確かめられ、例外にはなりません。
* Chrome の検証器 (BoringSSL の `pki/verify_certificate_chain.cc`) は、中間 CA の名前制約を常に適用します。信頼アンカーの名前制約は、信頼の設定で `enforce_anchor_constraints` が有効な場合にだけ適用します。

jiyu はリーフを名前制約付きの中間 CA で署名するため、どちらのブラウザでも、範囲外の名前の証明書は検証に失敗します (ADR 0015)。

## ワイルドカード証明書の照合（macOS）

同じく `security verify-cert` で、ホスト名の照合だけを確かめました。

* `*.shop.localhost` は `fix-cart.shop.localhost` に一致しました。
* `*.shop.localhost` は `api.main.shop.localhost` に一致しませんでした。
* `*.localhost` は `shop.localhost` に一致しませんでした。

この結果は、ワイルドカードは左端の 1 ラベルにしか一致せず、`*.localhost` は受理されないという ADR 0004 のコードの解釈と一致します。

## SSR ランタイムの CA 環境変数

Node.js の HTTPS サーバーを `127.0.0.1` で起動して上記の範囲内のリーフを提示させ、各ランタイムから `https://api.main.shop.localhost:<port>/` を取得しました。
Deno と Go では、同じ設定のまま公開サイト (`https://example.com/`) も取得しました。

* Node.js 26.9.0 は、`NODE_EXTRA_CA_CERTS` だけで、組み込みの `fetch` と `https` の両方が成功しました。
* Bun 1.4.2 も、`NODE_EXTRA_CA_CERTS` だけで、`fetch` と `https` の両方が成功しました。
* Deno 2.9.6 は、`DENO_CERT` だけで成功し、公開サイトの取得も失敗しませんでした。
* Go 1.26.7 は、macOS で `SSL_CERT_FILE` を無視しました。Root CA だけを渡しても、システムの CA と連結したバンドルを渡しても、ローカルの取得は失敗し、公開サイトの取得は成功しました。

macOS の Go 1.27 未満では、信頼ストアへの登録が唯一の経路になります。
Python はこの作業環境では実行が許可されず、確かめていません。

実装後には、jiyu が割り当てた URL (Python の開発サーバー) を、各ランタイムから `jiyu run` の有無で取得しました。

* Node.js と Bun は、`jiyu run` 無しでは `UNABLE_TO_GET_ISSUER_CERT_LOCALLY` で失敗し、`jiyu run` ありでは成功しました。
* macOS 付属の Python 3.9 と Ruby 2.6 は、`jiyu run` 無しでも成功しました。jiyu の Root CA を System キーチェーンで信頼済みの状態だったため、キーチェーンの信頼を参照していると考えられます。
* `jiyu run` の連結バンドル (キーチェーンから取得した 167 個の証明書と jiyu の Root CA) を `SSL_CERT_FILE` に渡した Python は、公開サイトの取得にも成功しました。
* 生成したフックを読み込んだ `zsh -c` は、URL を割り当てたリポジトリの中で両方の型の変数を設定し、`cd /tmp` の後は置換型の変数だけを外しました。

フックは、作業ディレクトリを物理パスで比較します。
デーモンが記録するプロセスの作業ディレクトリは物理パスで、macOS の `/var` のようにシンボリックリンクを含む論理パスとは一致しないためです。

home-manager は、`~/.zshenv` を Nix ストアへのシンボリックリンクとして置いていました。
このファイルに追記すると、読み取り専用のストアへの書き込みで失敗するか、管理元の設定と食い違います。
そのため jiyu は、シンボリックリンクの設定ファイルには書き込みません。
代わりに、追記する一行を示し、管理元の設定へ加えるよう案内します。

## 非対話のシェルと AI コーディングエージェント

Claude Code 2.1.272 は、コマンドを `/bin/zsh -c` で実行し、その先頭で対話シェルから取得した snapshot を読み込みます。
このシェルでは `rcs` と `globalrcs` が有効で、`~/.zshenv` が読み込まれます。
一方、`precmd_functions` と `chpwd_functions` は空で、`.zshrc` で登録したフックは存在しません。
snapshot が書き出す環境変数は、`PATH` だけでした。

そこで、一時的な `ZDOTDIR` を用意し、`.zshenv` に作業ディレクトリを判定する関数を置いて、`chpwd` フックにも登録しました。

* `zsh -c` をプロジェクトのディレクトリで起動すると、変数が設定されました。
* 別のディレクトリで起動してコマンドの中で `cd` した場合も、`chpwd` フックによって変数が設定されました。
* `zsh -l -c` でも同じ結果でした。
* 設定された変数は、子プロセスの Node.js と `sh -c` に引き継がれました。

fish では、`config.fish` に `--on-variable PWD` の関数を置くと、`fish -c` の中の `cd` でも変数が設定され、子プロセスに引き継がれました。

bash の非対話シェルは、`BASH_ENV` が指定されていなければ何も読み込まず、変数は設定されませんでした。
`BASH_ENV` を指定した場合は、変数が設定されました。

## デスクトップ通知の app bundle

UNUserNotificationCenter を呼び出すだけの Swift のプログラムを作成し、次の方法で実行しました。

* bundle に入れずに実行すると、`bundleProxyForCurrentProcess is nil` の例外で異常終了しました。
* ad hoc 署名した最小の bundle に実行ファイルをコピーして入れ、その実行ファイルを直接起動すると、bundle の識別子を取得し、通知の許可状態 (未決定) を取得できました。LaunchServices への登録も、`open` による起動も不要でした。
* bundle の実行ファイルをシンボリックリンクにすると、`codesign` が「main executable must be a regular file」として署名を拒否しました。
* ハードリンクにすると署名はできましたが、署名後の実行ファイルは別の inode に置き換わり、元のファイルは変わりませんでした。

実装後には、jiyu 自身の bundle (`~/.local/share/jiyu/jiyu.app`) で、画面上の操作を含めて次のことを確かめました。

* bundle の実行ファイルから許可を要求すると、macOS の確認が表示され、許可できました。ただし `requestAuthorizationWithOptions` の完了は、確認への応答を待たずに「Notifications are not allowed for this application」のエラーを返しました。そのため jiyu は、許可の状態を要求の後に読み直して判断します。
* LaunchAgent から起動した bundle のデーモンが出した通知は、送信元が jiyu として表示されました。
* 通知のクリックは、デーモンが main スレッドで main dispatch queue を回した状態で、通知センターの delegate に届きました。NSPasteboard への書き込みで、URL をコピーできました。
* 割り当てから通知の表示までは、約 1 秒でした (同時の割り当てをまとめる待ち時間を含みます)。

同じ検証の中で、macOS 付属の `python3` の本体が `Python3.framework` の中の `Python.app` で、アプリケーションとして除外されていたことが判明しました。
そのため、framework の中の `.app` は除外しないようにしました。

## 名前解決（macOS 27）

`/etc/resolver` が存在せず、`/etc/hosts` にも該当の記述が無い状態で、名前解決を確かめました。
`dscacheutil` と Node.js の `dns.lookup` は、`shop.localhost`、`fix-cart.shop.localhost`、`api.main.shop.localhost`、`a.b.c.d.localhost` をいずれも `::1` と `127.0.0.1` に解決しました。
`dscacheutil` は `::1` を先に返し、Node.js の `dns.lookup` は `127.0.0.1` を先に返したことがあるため、順序は呼び出し方によって異なります。

2026-11-10 に macOS 27.2 で、利用者が `jiyu hosts add` を実行しました。
jiyu は `*.localhost` がすでにループバックへ解決されることを示し、管理者の認可を求めず、`/etc/hosts` に何も書き込みませんでした。
これは、ほかの経路で名前を解決できる環境では何も登録しないという決定 ([jiyu hosts add / remove](../requirements.md#jiyu-hosts-add--remove)) のとおりです。
実際に `/etc/hosts` に書き込んで解決するところまでは、名前を解決できないマシンで確認する事項として残っています。

## launchd のソケット渡しでの標準ポート（macOS 27）

利用者が、自分の端末で `tools/probes/launchd-socket.sh` を実行しました。
このスクリプトは、`Sockets` で `127.0.0.1` の指定のポートを受け取る一時的な LaunchAgent を、`launchctl bootstrap gui/$UID` で登録します。
そのうえで curl で応答を確かめ、登録を外します。

80 番と 443 番のどちらでも、launchd が sudo 無しに bind したソケットをエージェントが受け取り、curl に応答しました。
非 root の `lsof` には、どちらのポートの待ち受けも表示されませんでした。
ソケットを持つのが root の launchd であるためと考えられます。

続けて `jiyu init` で、`127.0.0.1` と `::1` の 80 番と 443 番を `Sockets` に持つ LaunchAgent を登録しました。
launchd は IPv4 だけへのフォールバック無しに登録を受け付け、デーモンがソケットを受け取りました。
macOS 同梱の curl で、次のことを確かめました。

* `http://nothing.localhost/x` は、`307` で `https://nothing.localhost/x` へ転送されました。
* `https://nothing.localhost/` は、`-6` と `-4` のどちらでも `404` (割り当ての無い名前) を返し、証明書の検証も通りました。System キーチェーンに登録した jiyu の Root を、macOS の curl も信頼しています。

## 拡張機能を本物のブラウザで（2026-11-10）

macOS 27.2 (ビルド 26B123) と Google Chrome 157.0.8103.51 で、利用者が自分の端末で `cargo xtask probe` を実行しました。
承認の質問には利用者が答え、ほかの操作は probe と `jiyu browser` が行いました。

二つの Worktree (`main-2.jiyu-probe.localhost` と `fix-3.jiyu-probe.localhost`) のどちらでも、次のことがすべて成り立ちました。

* `[forward]` で jiyu が転送した `/api` への要求について、API は `Origin: http://localhost:3000` と、前を統一 Origin に替えた `Referer` を受け取りました。
* API が `Domain=localhost` で付けたクッキーは、その Worktree の名前のクッキーとして保たれ、その Worktree からの要求にだけ戻りました。
* 専用のブラウザから `https://httpbin.org/anything` を呼び出すと、jiyu がインターセプトして `Origin: http://localhost:3000` で届け、ページは応答を読み取ることができました。
* 二つの Worktree がほぼ同時にログインを始めると、認証サービスが統一 Origin へ返した応答は、`state` によってそれぞれログインを始めた Worktree へ戻りました。
* 実行の前後で、キーチェーンの証明書は一枚も増えませんでした。

インターセプト用の証明書を Chrome が警告無しに受け入れたため、起動時の引数で鍵を指定する方式 ([ADR 0039](../adr/0039-chromium-profile-for-interception.md)) は実機の Chrome で機能します。
ふだんのブラウザで開いたページから httpbin.org への要求は jiyu を通らず、インターセプトは専用のブラウザの中に限られました。

途中で見つけた問題はどれも probe の側にあり、jiyu の振る舞いは設計どおりでした。

* probe が PATH に無い jiyu を見つけられず、二つの開発サーバーが同じポートを選んで、片方が起動しませんでした (#280)。
* 偽の認証サービスが、ログインでない要求もログインとして数えていました (#282)。
* probe が消した Worktree を jiyu が忘れ、次の実行で新しい URL としてふだんのブラウザに開き、そこでもページのスクリプトが実行されました (#284)。

## 検証できなかったもの

次の事項は、この記録の範囲では確かめられませんでした。
いずれも、結果ごとの決定を[実装時に確認する事項](implementation-checks.md)に定めています。

* macOS 15 の `/etc/resolver/localhost` と Linux の Avahi (該当する環境がありません)

Python の CA 環境変数は、この時点では実行が許可されなかったため、実装後に確かめました ([SSR ランタイムの CA 環境変数](#ssr-ランタイムの-ca-環境変数))。
