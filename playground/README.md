# playground

jiyu を試すための開発サーバーを、言語ごとに最小の構成で置く
ツールチェーンは Nix の devShell でそろえる

## 準備

```sh
cd playground
nix develop
(cd node && pnpm install)
```

`nix develop` は Node.js、pnpm、Bun、Rust、Go、Ruby、Python と、Vite+ の `vp` を用意する
Vite+ は nixpkgs にまだないため、[nix-vite-plus](https://github.com/ryoppippi/nix-vite-plus) から入れる

`vp` は起動のたびに自身の環境を整える
devShell はその置き場所を `playground/.vp` に向け（`VP_HOME`）、シェルの設定ファイルを書き換えないようにしている（`VP_SELF_SETUP_NO_MODIFY_PATH=1`）
初回の `vp` は `.vp` にシムを作るだけで、ホームディレクトリには何も書かない

nix-vite-plus が対応するのは aarch64-darwin、aarch64-linux、x86_64-linux で、Intel の Mac は対象外である

## 起動

どれも `playground` で `nix develop` した後に実行する
jiyu を動かしていれば、起動から数秒で URL が割り当たる（`jiyu ls` で確かめられる）

- Vite と Bun と Nuxt と SvelteKit（モノレポ）：`cd node && vp run dev`
  フロントエンド（`apps/web`、Vite）と API（`apps/api`、Bun）と Nuxt（`apps/nuxt`）と SvelteKit（`apps/sveltekit`）が同時に起動する
- Rust：`cd rust && cargo run`
- Go：`cd go && go run .`
- Ruby：`cd ruby && ruby server.rb`
- Python：`cd python && python3 -m http.server 8000 --bind 127.0.0.1`
- Rails：`cd rails && jiyu run -- ruby server.rb`
- FastAPI：`cd fastapi && uvicorn main:app --reload --host 127.0.0.1 --port 8100`

FastAPI は、FastAPI 自身のドキュメントどおりの起動で URL が付く
`uvicorn` は preset で、シェバンが作るプロセス（`python /nix/store/…/bin/.uvicorn-wrapped main:app`）もコマンドの名前まで畳んで比べるためである
`python -m uvicorn main:app --reload --host 127.0.0.1 --port 8100` でも同じように付く

Rails だけ、`jiyu run` を付けて起動する
Puma がプロセスのタイトルを書き換えるためである
書き換えは起動したコマンドラインごと消してしまい、登録できるコマンドが残らない
`jiyu run` はプロセスの外にも印を残すため、タイトルを書き換えても明示は失われない（[ADR 0025](../docs/adr/0025-run-marks-outside-the-process.md)）
`jiyu run` を付けずに起動すると、`jiyu ls --all` に「何を起動したか名乗らない」プロセスとして出る

`pkill -f server.rb` で Rails を止めようとしても当たらない
タイトルを書き換えたあとのプロセスは、そのパターンに一致しないためである
`jiyu ls --all` か `lsof -nP -iTCP:3003 -sTCP:LISTEN` が示す pid を止める

## 割り当たる名前

ブランチが `main` の場合、次の名前になる（ADR 0017）
リポジトリの直下ではなくサブディレクトリで起動するため、作業ディレクトリ名が先頭に付く

- Vite：`https://web.main.jiyu.localhost`
- Bun：`https://api.main.jiyu.localhost`
- Nuxt：`https://nuxt.main.jiyu.localhost`
- SvelteKit：`https://sveltekit.main.jiyu.localhost`
- Rails：`https://rails.main.jiyu.localhost`
- FastAPI：`https://fastapi.main.jiyu.localhost`
- Rust：`https://rust.main.jiyu.localhost`
- Go：`https://go.main.jiyu.localhost`
- Ruby：`https://ruby.main.jiyu.localhost`
- Python：`https://python.main.jiyu.localhost`

各サーバーの待ち受けポート（Vite 5173、Bun 3000、Nuxt 3002、SvelteKit 3004、Rails 3003、FastAPI 8100、Rust 7878、Go 8081、Ruby 4567、Python 8000）は、jiyu を通さずに確かめるときにだけ使う
Nuxt が既定の 3000 ではないのは、Bun がそこにいるためである（`apps/nuxt/nuxt.config.ts`）
SvelteKit が既定の 5173 ではないのは、Vite がそこにいるためである（`apps/sveltekit/vite.config.js`）

HMR を確かめるには、Vite を開いたまま `node/apps/web/main.js` を書き換える
Nuxt なら `node/apps/nuxt/app.vue` の段落を、SvelteKit なら `node/apps/sveltekit/src/routes/+page.svelte` の段落を書き換える
SSR が効いていることは、画面の「Server-rendered at」の時刻が、読み込み直すまで変わらないことで分かる
