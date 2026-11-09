# 競合の実装

設計の入力として、portless、sptth、slim、Caddy のソースコードを 2026-09-19 に読み、jiyu の構成要素ごとに実装を比較した
読んだ版は portless が 05d8a9a、sptth が cd865e2、slim が 99d3b3d、Caddy が df77f8b である
確度は、特記しない限りソースコードで確認できた（実行しての検証はしていない）

## 全体の構成

portless は TypeScript（Node.js）で、利用者が起動コマンドを `portless run` で包み、ラッパーが `PORT` を注入して子プロセスを起動し、経路をファイルに登録する
プロキシは別プロセスで、`sudo` か LaunchDaemon（`/Library/LaunchDaemons`、root で常駐）として動く
経路の表は `~/.portless/routes.json` で、ディレクトリを使ったファイルロック（`mkdir` の排他、10 秒で古いロックとみなす）で書き込みを直列化し、プロキシはリクエストのたびに表を読む
表の各行は登録したラッパーの PID を持ち、PID が死んでいれば読み出し時に捨てる

sptth は Rust（tokio、hyper、rustls、rcgen、hickory-proto）で約 2,500 行の単一プロセスである
`sudo sptth config.toml` で前面に起動し、DNS サーバー、CA、HTTPS プロキシを一つのプロセスで動かす
経路は設定ファイルに静的に書き、起動後に増減しない
DNS とプロキシを `try_join!` で束ね、どちらかが失敗すればプロセス全体が終了する

slim は Go で、CLI が go-daemon でデーモンを fork し、Unix ドメインソケット上の一往復の JSON（status、reload、shutdown の 3 種）で制御する
経路は CLI が設定ファイルへ書き、デーモンへ reload を送ると表を丸ごと作り直して差し替える
自動起動の登録は持たない

Caddy は汎用の Web サーバーで、状態は JSON の設定一つにまとまり、管理 API（既定は `localhost:2019`）で設定を丸ごと差し替える
設定の差し替えでは新旧の設定が同じ待ち受けソケットを共有し（Unix では `SO_REUSEPORT` と参照カウントつきの共有リスナー）、接続を切らずに入れ替える

jiyu への示唆として、「起動に介在しない」要件のもとでは、portless と slim の「CLI が経路を登録する」構造は使えない
経路の表はデーモンが検知結果から作り、メモリ上で保持して永続化する形になる
経路の変更をプロキシへ反映する手段は、slim と Caddy が採る「表を丸ごと作り直して原子的に差し替える」方式が、リクエストごとにファイルを読む portless の方式より単純で速い
sptth のように一機能の失敗でプロセス全体を落とす構造は、縮退の要件（一つの機能の縮退がほかを妨げない）と両立しない

## 標準ポートの取得

portless は、プロキシを root で動かして 443 を直接取る
root のプロセスが利用者のホームの状態ファイルを読み書きするため、`SUDO_UID` を見て `chown` し直す処理がコードの随所にある
待ち受けは既定で `127.0.0.1` と `::1` の二つに明示して bind し、LAN 公開時だけ全インターフェースに広げる
一つのポートで TLS と平文 HTTP を受け、先頭 1 バイトが `0x16`（ClientHello）かどうかで振り分け、平文は HTTPS へリダイレクトする

slim は、非特権の 10080 / 10443 で待ち受け、macOS では pf の `rdr` 規則で `lo0` の `127.0.0.1` の 80 / 443 を転送する
`/etc/pf.anchors/com.slim` にアンカーを置き、`/etc/pf.conf` に読み込みの行を足し、`pfctl -E` で得た参照トークンを保存して、撤去時に `pfctl -X` で解放する
ただし転送規則は IPv4 だけで、`::1` に解決された名前は届かない
また待ち受けアドレスが `:10080` と `:10443`（全インターフェース）で、同一ネットワークの別の端末から直接到達できる
`IsLoaded` の確認にも `sudo pfctl` を使うため、`slim doctor` の実行が認可を要する

sptth は `sudo` で起動したプロセスが 443 を直接取る
Caddy は通常の bind に任せ、特権の扱いはサービス管理（systemd の `CAP_NET_BIND_SERVICE` など）の側に委ねる

jiyu への示唆として、常駐デーモンを一般ユーザーで動かす要件（[ADR](../adr/0006-standard-ports.md)）には、portless の「プロキシごと root」は合わない
slim の pf 転送は非特権のデーモンと両立するが、IPv6 のループバックの規則を足すこと、待ち受けをループバックに限ること、状態の確認を認可なしで行える手段にすること、の三点を補う必要がある
平文と TLS を一つのポートで受ける portless の振り分けは、縮退時に待ち受けを 8480 と 8443 に分ける jiyu では不要である

## 証明書の発行

portless は openssl の子プロセスで鍵と証明書を作る
Root CA は 10 年、リーフは 365 日で、ホスト名ごとのリーフをハンドシェイクの SNI コールバックで遅延発行し、メモリとディスクにキャッシュする
同じ名前の同時発行は Promise の表で一つにまとめる
リーフの SAN には、その名前に加えて一つ上の階層のワイルドカード（`chat.app.localhost` なら `*.app.localhost`）を入れる
SNI の名前が登録済みの経路かどうかを確かめずに発行するため、ループバックに届いた任意の名前でリーフが作られる
キャッシュを読むときに署名アルゴリズムを検査し、弱い署名の証明書は作り直す（過去に弱い署名で発行していた名残である）

slim は Go の標準ライブラリで作り、Root CA は RSA 2048 で 10 年、`MaxPathLen` 0、リーフは ECDSA P-256 で 825 日である
リーフの SAN に名前と `127.0.0.1`、`::1` を入れる
`GetCertificate` で登録済みの名前だけを受け付け、同じ名前の同時発行を singleflight でまとめ、残り 30 日未満か ECDSA でないリーフを作り直す

sptth は rcgen で作り、Root CA に名前制約も経路長の制限も付けない
リーフは設定に書いた名前ごとに起動時にまとめて発行し、ファイルの更新時刻から経過日数を見て作り直す（X.509 を解析しない）
SNI が表にない場合は既定の証明書を返してハンドシェイクを通す

Caddy は Root CA（10 年）の下に中間 CA（既定 7 日）を置き、リーフ（既定 12 時間）は中間 CA が署名する
中間 CA とルートの更新を 10 分ごとの保守で確かめ、寿命の残りが 2 割を切ったら作り直す
リーフの寿命が署名者の期限を超える場合は、署名者の期限に切り詰める
ハンドシェイク時の発行（on-demand TLS）は、名前ごとに許可を問い合わせるモジュールを必須にしている

jiyu への示唆として、SNI ごとの遅延発行と同時発行のまとめ上げは、[ADR](../adr/0004-certificate-issuance.md) の方針と一致する
発行してよい名前を絞ること（slim と Caddy）も要る
ただし jiyu は、割り当てていない名前にも案内ページを見せるため、登録済みの名前だけに絞るのではなく、jiyu の TLD の中の名前に限ったうえで、割り当てていない名前のリーフを溜めない形にする
portless の兄弟ワイルドカードは不要で、完全一致の SAN だけにする
Caddy の「中間 CA が署名し、中間 CA を短命にして保守で回す」構造は、名前制約つきの中間 CA（[ADR](../adr/0015-ca-name-constraints.md)）にそのまま使える
Caddy は中間 CA に名前制約を付けていないため、制約の付与は jiyu が独自に足す部分になる

## 信頼ストアへの登録

portless は macOS では一般ユーザーのままログインキーチェーンへ `security add-trusted-cert` し、OS の認可ダイアログで確認させる（root のときはシステムキーチェーンへ入れる）
信頼の確認は `security verify-cert` で行い、一度信頼を確かめた CA の SHA-256 指紋を `ca.trusted` に書いて、次回からは OS への問い合わせを省く
この近道のため、OS の側で信頼が外れても指紋が一致する限り信頼済みと判定する
Linux では配布ごとの証明書ディレクトリへ複製して更新コマンドを実行し、NSS（Firefox と Chromium）には登録しない

slim は `sudo security add-trusted-cert` でシステムキーチェーンへ登録し、初回の CA 生成の直後にだけ実行する
sptth も CA を新たに作ったときにだけ登録し、失敗すれば起動が失敗する

Caddy は smallstep の truststore ライブラリで、OS のストア、NSS（`certutil`）、Java のキーストアへ登録する
登録の前に Go の `x509.Certificate.Verify` で OS から信頼されているかを確かめ、信頼済みなら何もしない
登録の失敗はエラーログにとどめて起動を続け、`install_trust: false` で登録を試みないようにできる
`caddy trust` は稼働中のサーバーから管理 API 経由でルート証明書を受け取り、CLI のプロセスが登録する
このため認可のダイアログは利用者が打ったコマンドの直後に出る

jiyu への示唆として、Caddy の「CLI が登録し、デーモンは確かめるだけ」の分担は、デーモンが自発的に認可を求めない要件と一致する
portless の指紋による近道は、信頼の喪失を検知する要件と両立しないため、デーモンの起動時の確認では毎回 OS に問い合わせる
macOS で一般ユーザーのままログインキーチェーンへ登録できる点（portless）は、`jiyu init` で `sudo` を避ける手段の候補になる

## プロキシ本体

portless は Node.js の `http2.createSecureServer`（`allowHTTP1`）で HTTP/2 と HTTP/1.1 を受け、開発サーバーへは HTTP/1.1 の平文で転送する
WebSocket は、HTTP/1.1 の Upgrade と、HTTP/2 上の拡張 CONNECT（RFC 8441）の両方を扱う
後者では開発サーバー向けに `Sec-WebSocket-Key` を合成し、返ってきた `Sec-WebSocket-Accept` を自分で検証してから中継する
HMR やページ遷移で多発する RST_STREAM で Node が HTTP/2 セッションを切らないよう、リセットの許容量を引き上げている
開発サーバーへの接続は `localhost` を IPv4 と IPv6 の両方で試し、`::1` だけで待ち受けるサーバーにも届く
`Host` は利用者が開いた名前のまま渡し、`X-Forwarded-*` を付ける
独自ヘッダー `x-portless-hops` で通過回数を数え、5 回以上なら 508 を返して、開発サーバーのプロキシ設定（Vite の `changeOrigin`）を直す案内を出す

slim は Go の `httputil.ReverseProxy` で、`Host` を元の名前のまま `localhost:<port>` へ平文で転送し、HTTP/2 も有効にしている
パスの前方一致で転送先を分ける機能を持つ
CORS のオプションを有効にすると、開発サーバーの CORS ヘッダーを消し、任意の Origin を資格情報つきで許可する応答を付ける

sptth は hyper の HTTP/1.1 だけで受け、reqwest で開発サーバーへ転送する
リクエストと応答の本体を 10 MiB まで丸ごとメモリに読み込んでから転送し、`Upgrade` をホップバイホップのヘッダーとして落とす
このため WebSocket（HMR）も Server-Sent Events も通らない

Caddy は応答の種類で書き出しの間隔を変え、`text/event-stream`、長さ不明の応答、HTTP/2 の双方向ストリームは即時に書き出す
Upgrade した接続は乗っ取って双方向に複写し、設定の差し替えで接続を閉じるときは `stream_close_delay` の猶予を置ける
転送先に接続できないときに、`lb_try_duration` の間、250 ミリ秒ごとに接続を試し直せる（接続前の失敗に限るので、リクエストを二重に送らない）

jiyu への示唆として、HMR を通すには、portless の WebSocket の二経路（HTTP/1.1 の Upgrade と HTTP/2 の拡張 CONNECT）と、Caddy の即時書き出しの規則が要る
開発サーバーが HTTP/2 で応答しないことを前提に、クライアント側だけ HTTP/2 にする構成（portless と slim）で足りる
開発サーバーの再起動中に届いたリクエストは、Caddy の接続前の再試行を短い猶予で使えば、案内ページを出す回数を減らせる
ループの検出（portless の hops ヘッダー）は、フレームワーク互換の診断（[ADR](../adr/0014-framework-compat.md)）の材料になる
開発サーバーが HTTPS で待ち受ける場合の転送は、四つとも持たない

## 止まっている開発サーバーへのアクセス

portless は、未登録の名前に 404 と稼働中の経路の一覧を、接続できない経路に 502 のページを返す
502 のページは自動で読み込み直さない

slim は、接続できない場合に 502 のページを返し、`<meta http-equiv="refresh" content="2">` で 2 秒ごとに読み込み直す
未登録の名前には素の 404 を返す

jiyu への示唆として、案内ページの自動の読み込み直しは slim の方式で実現できるが、固定間隔の読み込み直しでは「応答できるようになってから 3 秒以内」の目標に対して最大 2 秒の遅れが乗る
開発サーバーの状態をデーモンが知っているので、案内ページから状態の変化を待つ長いリクエストを張り、応答できるようになった時点で読み込み直させる方が速い

## 名前解決

portless は、Safari がシステムのリゾルバーで `.localhost` を解決できない場合に備えて、既定で経路のホスト名を `/etc/hosts` の管理ブロック（`# portless-start` から `# portless-end`）へ書き込む
書き込みは root のプロキシが行い、一般ユーザーの CLI からはプロキシへ HMAC のチャレンジつきの要求を送って同期させる
管理ブロックが経路の集合と過不足なく一致するかを比べ、ずれていれば書き直す

slim は名前ごとに `127.0.0.1 <name> # slim` の行を `sudo` で足す
sptth はループバックに DNS サーバーを立て、表にある名前だけを答え、それ以外を上流の DNS へ転送する（OS の DNS を `127.0.0.1` に向ける前提）

jiyu への示唆として、`/etc/hosts` への書き込みを常駐プロセスが自動で行う portless の方式は、名前を足すたびの特権操作を利用者の明示的な指示に限る要件（[ADR](../adr/0003-name-resolution.md)）と両立しない
`jiyu hosts` は、管理ブロックではなく slim と同じ行ごとの印で自分の行を見分け、書き込むホスト名を DNS の名前として正しいものに限った（[ADR](../adr/0003-name-resolution.md)）

## 制御 API

slim は Unix ドメインソケット上で、1 接続に 1 往復の JSON を 30 秒の期限つきで送る
ソケットのディレクトリは `0755` で作り、ソケット自体の権限を絞っていない

Caddy の管理 API は既定で TCP の `localhost:2019` に置き、DNS リバインディングへの対策として `Host` を許可リストと照合し、ブラウザからの要求（`Sec-Fetch-Mode` を持つもの）には `Origin` の照合を課す
Unix ドメインソケットで待ち受けた場合は、ブラウザから到達できないため、これらの照合を行わない

jiyu への示唆として、制御 API を Unix ドメインソケットに置く決定（[ADR](../adr/0010-control-api-uds.md)）は、Caddy が TCP で負っているブラウザ対策を不要にする
同じユーザーに限る要件は、slim が欠いているソケットの権限（ディレクトリを `0700` にする）と、接続元の UID の確認で満たす
`jiyu watch` と `jiyu logs -f` のために、slim の一往復ではなく、イベントを流し続けられる形が要る

## 名前の組み立て

portless は `git worktree list` で worktree が複数あるかを確かめ、linked worktree で、かつブランチが `main` と `master` 以外のときだけ、ブランチ名の最後の区切り（`/` の後）を左に前置する
主の worktree と既定ブランチでは前置しない

jiyu は既定ブランチも省略せず、ブランチ名の全体を正規化して使う（[ADR](../adr/0017-url-naming.md)）
ブランチ名の最後の区切りだけを使う portless の方式では、`feat/cart` と `fix/cart` が同じ名前になる

## 出典

- https://github.com/vercel-labs/portless/tree/05d8a9a
- https://github.com/Jxck/sptth/tree/cd865e2
- https://github.com/nilbuild/slim/tree/99d3b3d
- https://github.com/caddyserver/caddy/tree/df77f8b
