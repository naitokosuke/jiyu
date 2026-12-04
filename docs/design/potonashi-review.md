# 先行実装 potonashi から取り込むもの

`potonashi` は jiyu と同じ約束を掲げた先行実装である
git の worktree から導いた `https://<branch>.<project>.localhost` を、ポート番号なしで、ブラウザに信頼された証明書で出す
Rust の単一バイナリ、macOS 専用、本体とテストで約 23,000 行、統合テストが 20 ファイル、Phase 0 alpha でリリースは未タグである

jiyu はこの先行実装の作り直しにあたる
大枠（worktree 由来の命名、ローカル CA と SNI ごとのリーフ証明書、launchd の常駐、設定のホットリロード、`run` による SSR 用の CA 環境変数、`doctor`）はどちらにもある
この文書は、potonashi にあって jiyu にないもののうち何を取り込むか、何を取り込まないか、その順番を決める

## 取り込むもの

### デバッガのポートを既定で除く

Node の `--inspect` は 9229、`--inspect-brk` は 9230、worker は 6499 で待ち受ける
これらは HTTP と WebSocket を話すため、応答確認を通ってしまう
`pnpm dev --inspect` のように一つのプロセスが二つのポートで待ち受けると、開発サーバーと並んでデバッガにも URL が付く
potonashi は既定の無視ポートとしてこの三つを持つ（`DEFAULT_IGNORED_PORTS`）
jiyu は、データベースなどの既知サービスを除く一覧にこの三つを加える

### `jiyu uninstall`

jiyu は `jiyu init` で LaunchAgent、アプリケーションバンドル、CA、システムキーチェーンの信頼を置く
potonashi の `uninstall` と同じく、`jiyu uninstall` で置いたものを逆順に外す
ファイルだけでなく、動いているデーモンと、フックを読み込んだシェルにも届かせる（[CLI](../requirements.md#cli)）

### `jiyu register` と `jiyu unregister`

コンテナの中、リモートのマシン、CI のように、待ち受けているプロセスがこのマシンから見えない場合、プロセスを見つける経路では URL を割り当てられない
potonashi は `register <port>` でその worktree を指定のポートに手で結び、`unregister` で外す
jiyu も同じ二つのコマンドで、ポートと作業場所を手で結び付ける（[ADR 0024](../adr/0024-registered-ports.md)）
[ADR 0023](../adr/0023-registered-dev-commands.md) の「どこかで登録させる」という決定の、手で登録する経路である

### Origin と Referer の書き換え

開発用の API が特定のオリジンしか受け付けない場合、`https://<branch>.<project>.localhost` から呼ぶと弾かれる
potonashi はプロジェクトごとに、上流へ渡す `Origin` と `Referer` を固定の値に差し替え、上流が返した `Access-Control-Allow-Origin` を本物のブラウザのオリジンへ戻す（`Vary: Origin` を足し、`Access-Control-Allow-Credentials` は保つ）
`Origin` を持たない要求（curl やサーバー間の通信）と WebSocket の昇格は素通しである

jiyu は同じ差し替えを、グローバル設定の `[projects.<名前>.rewrite]` で行う（[設定](../guide/configuration.md)）
自分の設定ファイルに自分で書く値であるため、承認の対象にしない
承認を要する側（プロジェクト設定によるパスごとの転送先と CORS の許可ヘッダーの付与）は拡張機能に属し、コア機能の後に置く

### プロジェクトのサービス宣言

monorepo で複数のサーバーが動くとき、どれがどの名前になるかを宣言で決めたい
potonashi は worktree に置く `.potonashi.toml` の `[expose]` で `web = 5173`、`api = 3000` のように書き、`web` は worktree の名前そのもの、ほかは `<サービス名>.<worktree の名前>` になる

jiyu は作業ディレクトリが worktree の下位ディレクトリなら、その名前を先頭のラベルにする規則を持つ（[ADR 0017](../adr/0017-url-naming.md)）
宣言はこれを上書きする形で、プロジェクト設定 `jiyu.toml` の `[services]` に置く（[プロジェクト設定](../guide/project-config.md)）
potonashi 側では、この宣言がないときの命名が「分かりにくく予測できない」という不満が未解決で残っている（potonashi #257）
jiyu の下位ディレクトリ規則は宣言なしでも予測できるので、宣言は補助であって前提ではない

### TLD の変更と内蔵の DNS

potonashi は `.test` などの TLD を Safari と curl のために持ち、内蔵の DNS サーバーで解決する
jiyu の既定は `.localhost` で、macOS 26 以降の Safari と curl はこれを自力で解決するため、そこでは何も置かない（[ADR 0003](../adr/0003-name-resolution.md)）
自力で解決できない環境に限り、jiyu は非特権ポートで DNS に答え、`/etc/resolver/<tld>` をその TLD だけについて置いて内蔵 DNS へ向ける
デーモンはこのファイルが自分を指しているときだけ DNS を上げる
ファイルの設置だけが `sudo` を要し、利用者が打ったコマンド（`jiyu init`、`jiyu doctor --fix`、`jiyu uninstall`）の直後にだけ行う

## 取り込まないもの

**推測による見分け**は取り込まない
potonashi は、自分のユーザーの待ち受けを列挙し、各プロセスの作業ディレクトリが git の worktree の中かを見て、`HEAD /` に答えたら公開する
jiyu は [ADR 0023](../adr/0023-registered-dev-commands.md) でこの推測を捨て、登録（preset、`dev_commands`、`jiyu run` の印）を要求することにした
potonashi 側の記録はこの判断を裏付けている
起動直後の応答確認を取りこぼして 502 を返した不具合（potonashi #192）は、連続 2 回外れるまで消さないヒステリシスで回避されている
命名の予測しにくさ（potonashi #257）も、推測が出発点にあることから来ている

**pf と sudo による標準ポートの取得**は取り込まない
potonashi は `sudo potonashi setup` で pf のアンカーを置き、:443 を非特権ポートへ転送する
jiyu は [ADR 0006](../adr/0006-standard-ports.md) で launchd のソケット渡しを第一候補に置き、sudo も pf も使わずに 80 と 443 を受け取る
こちらのほうが、置くものが少なく、外すものも少ない

**API ドメインの乗っ取り**は、ふだんのブラウザに対しては取り込まない
デプロイ済みの API ドメインを絶対 URL で呼ぶ画面のために、potonashi はそのドメインをローカルで終端して本物へ中継する
OS とふだんのブラウザの信頼ストアに、jiyu の名前の外に効く証明書を加えることになり、[ADR 0015](../adr/0015-ca-name-constraints.md) の名前制約と両立しない
jiyu は [ADR 0013](../adr/0013-browser-scoped-proxy-intercept.md) で、`jiyu browser` が起動する専用のブラウザの中だけで行う形に決めた
拡張機能に属し、コア機能の後に置く

## あとで

配布（`jiyu self-update` による自己入れ替え、インストーラ、署名、SBOM）は、[実装の順番](README.md#実装の順番)の配布と撤去の段階で行う

CA の秘密鍵の保護（利用者から読めない場所への移動、Secure Enclave）は、potonashi が別プロセスの署名役で解いている
jiyu は常駐に sudo を使わないので、同じ形は取れない
jiyu は中間 CA の鍵を Secure Enclave の中で作る形で扱った（[ADR 0043](../adr/0043-ca-key-in-secure-enclave.md)）
