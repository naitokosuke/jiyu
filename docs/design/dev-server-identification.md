# 開発サーバーの見分け方

状態：採用（[ADR 0023](../adr/0023-registered-dev-commands.md)）

待ち受けているプロセスのうち、どれに URL を割り当てるかを決める仕組みを定める

## 経緯

PoC は、除外の規則を積み重ねて開発サーバーを推測し、規則を足すたびに別の誤りが出た（[PoC で分かったこと](poc-findings.md)）
続く案（[ADR 0021](../adr/0021-code-roots.md)、[ADR 0022](../adr/0022-dev-server-identification.md)）も推測を残し、規則が増えるたびに新しい例外が見つかった
推測をやめ、登録したコマンドで起動したものだけを開発サーバーとする

## 開発サーバーの条件

待ち受けているプロセス本人か、その祖先のコマンドラインが、登録したコマンドと一致するものを開発サーバーとする
どれとも一致しないものには、URL を割り当てない

祖先も見るのは、利用者が打つコマンドと、実際に待ち受けるプロセスが別であることが多いためである
`vp run dev` と登録すれば、その下で待ち受ける `vite` も、`vp run dev` の子孫として開発サーバーになる
AI コーディングエージェントが `zsh -c` で実行した場合も、祖先にある `vp run dev` と一致する

一致した場合も、HTTP か HTTPS で応答するかを確かめてから割り当てる（PoC の判定をそのまま使う）
自分自身、他のユーザー、Docker、無視リストに当たるものは、登録と一致しても除外する

## 登録

登録は、preset と利用者の登録からなる

### preset

jiyu が用意する定番のコマンドの一覧で、最初から有効にする
定番のツールを使う利用者は、何も書かずに使える

preset には、実物で起動して一致を確かめたコマンドだけを載せる（[ADR 0014](../adr/0014-framework-compat.md)）
最初に載せるのは、playground で jiyu を通して確かめた次のコマンドである

- `vp run dev`（Vite と Bun）
- `cargo run`
- `go run`
- `python -m http.server`
- `uvicorn`、`python -m uvicorn`（FastAPI）

`uvicorn` を二通り載せるのは、Python のコマンドに綴りが二つあるためである
`bin` の中のコンソールスクリプトと、インタプリタが `-m` で動かすモジュールで、後者はスクリプトのパスを持たないため畳めない

続いて、次のコマンドを実物で確かめてから載せる

- パッケージマネージャーの開発用スクリプト（`pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`bun run dev`、`deno task dev`）
- フレームワークのコマンド（`bin/rails server`、`bin/dev`、`manage.py runserver`、`flask run`、`mix phx.server`、`php artisan serve`）

`gunicorn` は載せない
本番の WSGI サーバーとして使うのが標準で、開発サーバーを意味するとは言い切れないためである
`fastapi dev` も、playground の FastAPI に CLI（`fastapi[standard]`）が入っておらず実物で確かめられないため、確かめるまで載せない

preset は、設定で個別に無効にできる

### 利用者の登録

グローバル設定かプロジェクト設定の `dev_commands` に、コマンドを書く

```toml
dev_commands = ["ruby server.rb", "./bin/server"]
```

プロジェクト設定に書けば、チームで共有できる
登録は、そのプロセスに URL を割り当てることしか変えないため、プロジェクトの承認（[ADR 0016](../adr/0016-project-approval.md)）は要さない

## 一致の規則

コマンドは、空白で区切った語の並びとして比べる
登録した語の並びが、プロセスのコマンドラインの先頭と一致すれば、一致とする
後ろに引数が続いてもよい（`cargo run` は `cargo run --bin api` と一致する）

最初の語は、実行ファイルの名前（パスを除いた部分）で比べる
`/usr/local/bin/cargo run` も `cargo run` と一致する

別の実行系の上で動くコマンドは、実行系を読み飛ばして比べる
`pnpm` は `node /path/to/pnpm.cjs dev` のように Node.js の上で動くため、`node` とスクリプトのパスを読み飛ばし、スクリプトの名前（`pnpm`）から比べる
Python のコンソールスクリプトも同じ形で、シェバンが `python /path/to/bin/uvicorn main:app` というプロセスを作るため、`uvicorn` から比べる

スクリプトの名前は、拡張子が実行系のもの（`.js`、`.cjs`、`.mjs`、`.ts`）なら落とし、`.py` なら残す
`pnpm.cjs` が `pnpm` と呼ばれるのに対し、Django のスクリプトは `manage.py` という名前で呼ばれるためである

`-m` と `-c` の後ろは読み飛ばさない
`-m` はモジュール、`-c` はコード文字列で、どちらもスクリプトのパスではないためである
読み飛ばすと、`python -m http.server` が `http.server` になり、コード文字列の中のパスがコマンドの名前として読まれる

## jiyu run

`jiyu run <コマンド>` は、登録なしで一回の起動だけを明示する
子プロセスに目印の環境変数を渡し、デーモンは待ち受けているプロセスの環境変数に目印があれば開発サーバーとみなす
目印は子孫にも引き継がれ、デーモンとのやり取りを要さないため、デーモンを後から起動しても明示は失われない
環境変数には秘密の値が含まれうるため、デーモンは目印の変数だけを見て、ほかの値は保持も記録もしない

開発に使っている Mac で、端末から起動したプロセスの環境変数を読めることを確かめた（`ps -E`）

## 一致しなかったもの

登録と一致しなかったプロセスは、`jiyu ls --all` に次のものとともに示す

- 登録と一致しなかったこと
- そのプロセスと祖先のコマンドライン（登録するときに、どのコマンドを書けばよいかが分かるように）
- `dev_commands` への書き方と、`jiyu run` で起動する方法

## この Mac での見込み

2026-09-20 の時点で動いていたものと、`cargo test` の実行中に現れたものに当てはめると、次のようになる

- playground の Python（`python -m http.server`）：preset と一致し、開発サーバーになる
- 常駐のアプリ 7 つと jiyu のデーモン：どの登録とも一致せず、除外される
- `cargo test` が立てたテスト用のサーバー 2 つ：`cargo test` は `cargo run` と一致せず、除外される

playground のほかのサーバーは、起動の仕方から見込む

- Vite と Bun（`vp run dev`）、Rust（`cargo run`）、Go（`go run .`）：preset と一致する
- Ruby（`ruby server.rb`）：preset と一致しない。`dev_commands` に `ruby server.rb` を書くか、`jiyu run ruby server.rb` で起動する

## 検証の方法

判定を、プロセスの情報（コマンドライン、祖先のコマンドライン、目印の有無）と登録の一覧から決まる純粋な関数にする
実物から採ったプロセスの記録で、表駆動のテストを書く
preset を一つ足すたびに、そのコマンドで起動した実物の記録も足す

## 未決のこと

- 一つのプロセスが複数のポートで待ち受ける場合（PoC では `jiyu-proxy-2` のように二つ目の URL が付いた）に、どのポートを URL にするか
- 短命なサーバーの扱い（割り当ててすぐ消えた URL を、停止中として保持し続けるか）
- 一致しなかったものを、`jiyu ls --all` から選んで登録する CLI を用意するか
- `jiyu run` で名前を上書きできるようにするか
