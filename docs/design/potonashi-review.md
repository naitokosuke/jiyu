# 先行実装 potonashi から取り込むもの

jiyu と同じ約束を掲げた先行実装に、`potonashi` があります。
`potonashi` は、git の worktree から導いた `https://<branch>.<project>.localhost` を、ポート番号なしで、ブラウザに信頼された証明書で提供します。
Rust の単一バイナリで、macOS 専用です。
規模は本体とテストで約 23,000 行、統合テストが 20 ファイルで、Phase 0 alpha の段階にあり、リリースはまだタグ付けされていません。

jiyu は、この先行実装の作り直しにあたります。
大枠 (worktree 由来の命名、ローカル CA と SNI ごとのリーフ証明書、launchd の常駐、設定のホットリロード、`run` による SSR 用の CA 環境変数、`doctor`) は、どちらにもあります。
この文書では、potonashi にあって jiyu に無いもののうち、何を取り込み、何を取り込まないか、その順番を決定します。

## 取り込むもの

### デバッガのポートを既定で除く

Node のデバッガは、`--inspect` では 9229、`--inspect-brk` では 9230、worker では 6499 で待ち受けます。
これらのポートは HTTP と WebSocket を話すため、応答確認を通ってしまいます。
`pnpm dev --inspect` のように一つのプロセスが二つのポートで待ち受けると、開発サーバーと並んでデバッガにも URL が付きます。
potonashi は、既定の無視ポートとしてこの三つを持っています (`DEFAULT_IGNORED_PORTS`)。
jiyu は、データベースなどの既知サービスを除く一覧に、この三つを加えます。

### `jiyu uninstall`

jiyu は、`jiyu init` で LaunchAgent、アプリケーションバンドル、CA、システムキーチェーンの信頼を置きます。
potonashi の `uninstall` と同じく、`jiyu uninstall` で置いたものを逆順に外します。
外す処理は、ファイルだけでなく、動いているデーモンと、フックを読み込んだシェルにも届かせます ([CLI](../requirements.md#cli))。

### `jiyu register` と `jiyu unregister`

コンテナの中、リモートのマシン、CI のように、待ち受けているプロセスがこのマシンから見えない場合があります。
その場合、プロセスを見つける経路では URL を割り当てることができません。
potonashi は、`register <port>` でその worktree を指定のポートに手で結び、`unregister` で外します。
jiyu も同じ二つのコマンドで、ポートと作業場所を手で結び付けます ([ADR 0024](../adr/0024-registered-ports.md))。
これは、[ADR 0023](../adr/0023-registered-dev-commands.md) の「どこかで登録させる」という決定のうち、手で登録する経路です。

### Origin と Referer の書き換え

開発用の API が特定のオリジンしか受け付けない場合、`https://<branch>.<project>.localhost` から呼ぶと拒否されます。
potonashi は、プロジェクトごとに、上流へ渡す `Origin` と `Referer` を固定の値に差し替えます。
そして、上流が返した `Access-Control-Allow-Origin` を、本物のブラウザのオリジンへ戻します (`Vary: Origin` を足し、`Access-Control-Allow-Credentials` は保つ)。
`Origin` を持たない要求 (curl やサーバー間の通信) と WebSocket の昇格は、そのまま通します。

jiyu は同じ差し替えを、グローバル設定の `[projects.<名前>.rewrite]` で行います ([設定](../guide/configuration.md))。
利用者が自分の設定ファイルに自分で書く値であるため、承認の対象にはしません。
承認を要する側 (プロジェクト設定によるパスごとの転送先と、CORS の許可ヘッダーの付与) は拡張機能に属するため、コア機能の後に置きます。

### プロジェクトのサービス宣言

monorepo で複数のサーバーが動くときには、どれがどの名前になるかを宣言で決めたいという要求があります。
potonashi では、worktree に置く `.potonashi.toml` の `[expose]` に、`web = 5173`、`api = 3000` のように記述します。
`web` は worktree の名前そのものになり、ほかは `<サービス名>.<worktree の名前>` になります。

jiyu は、作業ディレクトリが worktree の下位ディレクトリであれば、その名前を先頭のラベルにする規則を持っています ([ADR 0017](../adr/0017-url-naming.md))。
宣言はこの規則を上書きする形で、プロジェクト設定 `jiyu.toml` の `[services]` に置きます ([プロジェクト設定](../guide/project-config.md))。
potonashi では、この宣言が無いときの命名が「分かりにくく予測できない」という不満が、未解決のまま残っています (potonashi #257)。
jiyu の下位ディレクトリの規則は宣言なしでも予測できるため、宣言は補助であって前提ではありません。

### TLD の変更と内蔵の DNS

potonashi は、Safari と curl のために `.test` などの TLD を持ち、内蔵の DNS サーバーで解決します。
jiyu の既定は `.localhost` です。
macOS 26 以降の Safari と curl はこれを自力で解決するため、その環境では何も置きません ([ADR 0003](../adr/0003-name-resolution.md))。
自力で解決できない環境に限り、jiyu は非特権ポートで DNS に答えます。
そして、`/etc/resolver/<tld>` をその TLD だけについて置き、内蔵 DNS へ向けます。
デーモンは、このファイルが自分を指しているときだけ DNS を起動します。
`sudo` を要するのはファイルの設置だけで、設置は利用者が打ったコマンド (`jiyu init`、`jiyu doctor --fix`、`jiyu uninstall`) の直後にだけ行います。

## 取り込まないもの

推測による見分けは、取り込みません。
potonashi は、自分のユーザーの待ち受けを列挙し、各プロセスの作業ディレクトリが git の worktree の中にあるかを調べ、`HEAD /` に答えたら公開します。
jiyu は [ADR 0023](../adr/0023-registered-dev-commands.md) でこの推測を捨て、登録 (preset、`dev_commands`、`jiyu run` の印) を要求することにしました。
potonashi 側の記録も、この判断を裏付けています。
起動直後の応答確認を取りこぼして 502 を返した不具合 (potonashi #192) は、連続 2 回外れるまで消さないヒステリシスで回避されています。
命名の予測しにくさ (potonashi #257) も、推測が出発点にあることに起因しています。

pf と sudo による標準ポートの取得は、取り込みません。
potonashi は、`sudo potonashi setup` で pf のアンカーを置き、:443 を非特権ポートへ転送します。
jiyu は [ADR 0006](../adr/0006-standard-ports.md) で launchd のソケット渡しを第一候補に置き、sudo も pf も使わずに 80 と 443 を受け取ります。
この方式のほうが、置くものが少なく、外すものも少なく済みます。

API ドメインの乗っ取りは、ふだんのブラウザに対しては取り込みません。
potonashi は、デプロイ済みの API ドメインを絶対 URL で呼ぶ画面のために、そのドメインをローカルで終端して本物へ中継します。
この方式では、OS とふだんのブラウザの信頼ストアに、jiyu の名前の外に効く証明書を加えることになります。
これは、[ADR 0015](../adr/0015-ca-name-constraints.md) の名前制約と両立しません。
jiyu は [ADR 0013](../adr/0013-browser-scoped-proxy-intercept.md) で、`jiyu browser` が起動する専用のブラウザの中だけで乗っ取りを行う形に決めました。
この機能は拡張機能に属するため、コア機能の後に置きます。

## あとで

配布 (`jiyu self-update` による自己入れ替え、インストーラ、署名、SBOM) のうち、インストールスクリプトとタグで動くリリースのワークフローは実装しました。
`jiyu self-update`、署名、SBOM は残っています ([要件定義書](../requirements.md#配布形式))。

CA の秘密鍵の保護 (利用者から読めない場所への移動、Secure Enclave) を、potonashi は別プロセスの署名役で解決しています。
jiyu は常駐に sudo を使わないため、同じ形を取ることはできません。
jiyu は、中間 CA の鍵を Secure Enclave の中で作る形で、この問題を扱いました ([ADR 0043](../adr/0043-ca-key-in-secure-enclave.md))。
