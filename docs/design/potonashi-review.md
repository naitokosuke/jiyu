# 先行実装 potonashi から取り込むもの

`potonashi` は jiyu と同じ約束を掲げた先行実装である
git の worktree から導いた `https://<branch>.<project>.localhost` を、ポート番号なしで、ブラウザに信頼された証明書で出す
Rust の単一バイナリ、macOS 専用、本体とテストで約 23,000 行、統合テストが 20 ファイル、Phase 0 alpha でリリースは未タグである

jiyu はこの先行実装の作り直しにあたる
大枠（worktree 由来の命名、ローカル CA と SNI ごとのリーフ証明書、launchd の常駐、設定のホットリロード、`run` による SSR 用の CA 環境変数、`doctor`）はどちらにもある
この文書は、potonashi にあって jiyu にないもののうち何を取り込むか、何を取り込まないか、その順番を決める

## 取り込むもの

### 1. デバッガのポートを既定で除く

Node の `--inspect` は 9229、`--inspect-brk` は 9230、worker は 6499 で待ち受ける
これらは HTTP と WebSocket を話すため、jiyu の応答確認（`HEAD /`）を通ってしまう
`pnpm dev --inspect` のように一つのプロセスが二つのポートで待ち受けると、開発サーバーと並んでデバッガにも URL が付く
potonashi は既定の無視ポートとしてこの三つを持つ（`DEFAULT_IGNORED_PORTS`）
jiyu にはデータベースなどの既知サービスを除く仕組みがすでにあるので、そこに加える

### 2. `jiyu uninstall`

jiyu は `jiyu init` で LaunchAgent、アプリケーションバンドル、CA、システムキーチェーンの信頼を置く
それを取り除く手段がない
potonashi は `uninstall` を持ち、置いたものを逆順に外す
入れたものを外せないツールを常駐させるのは、試してもらう相手に対して不誠実である

### 3. `jiyu register` と `jiyu unregister`

jiyu はプロセスを見つけることでしか URL を割り当てられない
コンテナの中、リモートのマシン、CI のように、待ち受けているプロセスがこのマシンから見えない場合は打つ手がない
potonashi は `register <port>` でその worktree を指定のポートに手で結び、`unregister` で外す
ADR 0023 は「どこかで登録させる」という決定であり、手で登録する経路はその素直な延長である

### 4. Origin と Referer の書き換え

開発用の API が特定のオリジンしか受け付けない場合、`https://<branch>.<project>.localhost` から呼ぶと弾かれる
potonashi はプロジェクトごとに、上流へ渡す `Origin` と `Referer` を固定の値に差し替え、上流が返した `Access-Control-Allow-Origin` を本物のブラウザのオリジンへ戻す（`Vary: Origin` を足し、`Access-Control-Allow-Credentials` は保つ）
`Origin` を持たない要求（curl やサーバー間の通信）と WebSocket の昇格は素通しである
jiyu がポート番号のない URL を配る以上、オリジンが変わることで壊れる相手は必ず出る

### 5. プロジェクトのサービス宣言

monorepo で複数のサーバーが動くとき、どれがどの名前になるかを宣言で決めたい
potonashi は worktree に置く `.potonashi.toml` の `[expose]` で `web = 5173`、`api = 3000` のように書き、`web` は worktree の名前そのもの、ほかは `<サービス名>.<worktree の名前>` になる
jiyu は作業ディレクトリが worktree の下位ディレクトリなら、その名前を先頭のラベルにする規則をすでに持つ（[ADR 0017](../adr/0017-url-naming.md)）
宣言はこれを上書きする形で足す

potonashi 側では、この宣言がないときの命名が「分かりにくく予測できない」という不満が未解決で残っている（potonashi #257）
jiyu の下位ディレクトリ規則は宣言なしでも予測できるので、宣言は補助であって前提ではない

## 取り込まないもの

**推測による見分け**は取り込まない
potonashi は、自分のユーザーの待ち受けを列挙し、各プロセスの作業ディレクトリが git の worktree の中かを見て、`HEAD /` に答えたら公開する
jiyu は [ADR 0023](../adr/0023-registered-dev-commands.md) でこの推測を捨て、登録（preset、`dev_commands`、`jiyu run` の印）を要求することにした
potonashi 側の記録はこの判断を裏付けている
起動直後の応答確認を取りこぼして 502 を返した不具合（potonashi #192）は、連続 2 回外れるまで消さないヒステリシスで回避されている
命名の予測しにくさ（potonashi #257）も、推測が出発点にあることから来ている

**pf と sudo による標準ポートの取得**は取り込まない
potonashi は `sudo potonashi setup` で pf のアンカーを置き、:443 を非特権ポートへ転送する
jiyu は [ADR 0006](../adr/0006-standard-ports.md) で launchd のソケット渡しを第一候補に置き、sudo も pf も使わずに 80 と 443 を受け取れている
こちらのほうが、置くものが少なく、外すものも少ない

**`.test` などの TLD と内蔵の DNS サーバー**は今は取り込まない
potonashi はこれを Safari と curl のために持つが、jiyu の `*.localhost` はこのマシンの Safari と curl から解決できている（`jiyu doctor` の名前解決の項目）
解決できない環境が実際に見つかってから作る

**API ドメインの乗っ取り**は今は取り込まない
デプロイ済みの API ドメインを絶対 URL で呼ぶ画面のために、potonashi はそのドメインをローカルで終端して本物へ中継する
`/etc/resolver` への書き込みと CA の名前制約の作り直しが要り、sudo を避けるという jiyu の立ち位置と衝突する
Origin の書き換えを入れたうえで、それでも足りない場面が出てから考える

## あとで

配布（`jiyu upgrade` による自己入れ替え、cargo-dist、インストーラ、署名、SBOM）は、PoC を抜けてから行う
CA の秘密鍵の保護（利用者から読めない場所への移動、Secure Enclave）は、potonashi が別プロセスの署名役で解いている
jiyu は sudo を使わないので、同じ形は取れない
鍵をキーチェーンに預ける経路を含めて、独立した課題として扱う
