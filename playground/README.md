# playground

jiyu を試すための開発サーバーを、言語ごとに最小の構成で置く
ツールチェーンは Nix の devShell でそろえる

## 準備

```sh
cd playground
nix develop
(cd node && pnpm install)
(cd laravel && composer install && pnpm install)
```

`nix develop` は Node.js、pnpm、Bun、Rust、Go、Ruby、PHP、Python、Elixir と、Vite+ の `vp` を用意する
Rails と Django は devShell に入っているため、playground の中に何も入れずに動く
Vite+ は nixpkgs にまだないため、[nix-vite-plus](https://github.com/ryoppippi/nix-vite-plus) から入れる

devShell に入れられないのは Phoenix と Laravel の二つである

Phoenix はプログラムではなく hex のパッケージの集まりで、nixpkgs にも入っていない
`playground/phoenix/server.exs` は必要なものを `Mix.install` で宣言し、初回の起動でだけ hex から取り寄せる
取り寄せたものはユーザーのキャッシュディレクトリ（macOS なら `~/Library/Caches/mix`）に置かれ、hex 自身は `~/.mix/archives` に入る
playground の中には何も残らない
初回は 15 個のパッケージの取得とコンパイルで一分ほどかかり、二回目からはキャッシュから起動する

Laravel も nixpkgs になく、Composer 以外の届き方を持たない
devShell が用意するのは PHP と Composer までで、`playground/laravel/composer.json` が要求するのは `laravel/framework` 一つである
`playground/node` が `pnpm install` を要るのと同じ扱いになる

`vp` は起動のたびに自身の環境を整える
devShell はその置き場所を `playground/.vp` に向け（`VP_HOME`）、シェルの設定ファイルを書き換えないようにしている（`VP_SELF_SETUP_NO_MODIFY_PATH=1`）
初回の `vp` は `.vp` にシムを作るだけで、ホームディレクトリには何も書かない

nix-vite-plus が対応するのは aarch64-darwin、aarch64-linux、x86_64-linux で、Intel の Mac は対象外である

## 起動

どれも `playground` で `nix develop` した後に実行する
jiyu を動かしていれば、起動から数秒で URL が割り当たる（`jiyu ls` で確かめられる）

- JavaScript のフレームワーク（モノレポ）：`cd node && vp run dev`
  フロントエンド（`apps/web`、Vite）と API（`apps/api`、Bun）と Nuxt（`apps/nuxt`）と SvelteKit（`apps/sveltekit`）と Next.js（`apps/nextjs`）と Astro（`apps/astro`）と React Router（`apps/react-router`）が同時に起動する
  七つ同時に起動すると、最初の一回は読み込みが重なり、ポートを開けてから答えられるようになるまでに十秒近くかかるものが出る
  jiyu はその間も判定し直すため、答えられるようになった時点で URL が付く（#144）
  一つずつ試すなら、各アプリのディレクトリで `pnpm dev` や `npm run dev` を打っても URL が付く（どちらも preset である）
- Rust：`cd rust && cargo run`
- Go：`cd go && go run .`
- Ruby：`cd ruby && ruby server.rb`
- Python：`cd python && python3 -m http.server 8000 --bind 127.0.0.1`
- Rails：`cd rails && jiyu run -- ruby server.rb`
- Laravel：`cd laravel && php artisan serve --port=8001`
  資材と HMR は二つめの開発サーバーが配る：`cd laravel && jiyu run -- pnpm dev`
- FastAPI：`cd fastapi && uvicorn main:app --reload --host 127.0.0.1 --port 8100`
- Django：`cd django && python manage.py runserver 8200`
- Phoenix：`cd phoenix && jiyu run -- elixir server.exs`

Django は、Django 自身のドキュメントどおりの起動で URL が付く
`manage.py runserver` は preset で、`python manage.py runserver 8200` はコマンドの名前まで畳むと `manage.py runserver 8200` になるためである
`--reload` の FastAPI と同じく、待ち受けるのはリローダーが作る子だが、親子とも同じコマンドラインを持つため一行にまとまる

Phoenix は `jiyu run` を付ける
`elixir server.exs` も `mix phx.server` も、登録されたコマンドではないためである
`elixir` は `exec` で `beam.smp` になりきるため、`jiyu run` が自分の pid に残した印は、そのまま待ち受けるプロセスを指す（この Mac で測ったところ、印の名前の pid と、4000 番を持つ `beam.smp` の pid は同じだった）
`beam.smp` は 4000 番のほかに loopback のポートをもう一つ開く（測ったときは 50142 番）が、URL が付くのは HTTP で応えたポートだけである
以前はここだけ `jiyu register 4000` が要った
`beam.smp` が「HTTP を話さない既知のサービス」として、登録したコマンドや `jiyu run` の印を見るより前に外されていたためである（[#146](https://github.com/naitokosuke/jiyu/issues/146)）

FastAPI は、FastAPI 自身のドキュメントどおりの起動で URL が付く
`uvicorn` は preset で、シェバンが作るプロセス（`python /nix/store/…/bin/.uvicorn-wrapped main:app`）もコマンドの名前まで畳んで比べるためである
`python -m uvicorn main:app --reload --host 127.0.0.1 --port 8100` でも同じように付く

Rails だけ、`jiyu run` を付けて起動する
Puma がプロセスのタイトルを書き換えるためである
書き換えは起動したコマンドラインごと消してしまい、登録できるコマンドが残らない
`jiyu run` はプロセスの外にも印を残すため、タイトルを書き換えても明示は失われない（[ADR 0025](../docs/adr/0025-run-marks-outside-the-process.md)）
`jiyu run` を付けずに起動すると、`jiyu ls --all` に「何を起動したか名乗らない」プロセスとして出る

Laravel も、Laravel 自身のドキュメントどおりの起動で URL が付く
`php artisan serve` は preset である（#147）
待ち受けるのは `artisan serve` が起動する PHP の組み込みサーバーで、こちらは `public/` で動くが、名前は `php artisan serve` を打ったディレクトリから取る（[ADR 0017](../docs/adr/0017-url-naming.md)）

Vite のほうだけ `jiyu run` を付ける
`pnpm dev` は preset なので付けなくても URL は付くが、`vite.config.js` が読む `JIYU_URL` を渡すのは `jiyu run` だけだからである

Vite 側に `server.origin` を書くのは、画面が資材をどこから読むかを決めるのが Vite 側の設定だからである
`public/hot` に書かれた origin がそのまま `<script src>` になり、既定ではそれが `http://[::1]:5174` になる
書き込む値は `jiyu run` が `JIYU_URL` で渡すため、`vite.config.js` に `origin: process.env.JIYU_URL` と書いてあれば、どのブランチでもどの worktree でも正しい（#148）
`jiyu run` を付けずに起動すると画面は出るが、資材は混在コンテンツとしてブラウザに止められる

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
- Next.js：`https://nextjs.main.jiyu.localhost`
- Astro：`https://astro.main.jiyu.localhost`
- React Router：`https://react-router.main.jiyu.localhost`
- Rails：`https://rails.main.jiyu.localhost`
- Laravel の PHP：`https://laravel.main.jiyu.localhost`
- Laravel の Vite：`https://laravel-2.main.jiyu.localhost`
- FastAPI：`https://fastapi.main.jiyu.localhost`
- Django：`https://django.main.jiyu.localhost`
- Phoenix：`https://phoenix.main.jiyu.localhost`
- Rust：`https://rust.main.jiyu.localhost`
- Go：`https://go.main.jiyu.localhost`
- Ruby：`https://ruby.main.jiyu.localhost`
- Python：`https://python.main.jiyu.localhost`

Laravel の二つだけ、同じディレクトリで二つの開発サーバーが動く
画面を配る PHP は `public/` で待ち受けるが、名前は `php artisan serve` を打った `laravel` から取り、資材を配る Vite も同じ `laravel` で動くためである
同じディレクトリの二つは連番のサフィックスで区別され、先に検知された方が素の名前を持つ（[ADR 0017](../docs/adr/0017-url-naming.md)）
上の並びは、上に書いた順（PHP、Vite）で起動した場合の名前である

各サーバーの待ち受けポート（Vite 5173、Bun 3000、Nuxt 3002、SvelteKit 3004、Next.js 3005、Astro 4321、React Router 3007、Rails 3003、Laravel 8001、Laravel の Vite 5174、FastAPI 8100、Django 8200、Phoenix 4000、Rust 7878、Go 8081、Ruby 4567、Python 8000）は、jiyu を通さずに確かめるときにだけ使う

既定のポートのままなのは Vite、Astro、Phoenix である
Nuxt と Next.js の既定の 3000 には Bun がいて、SvelteKit と React Router の既定の 5173 には Vite がいて、Django の既定の 8000 には Python の `http.server` がいる
Django は FastAPI の 8100 の次を取って 8200 にし、Phoenix は 4000 番台の隣人が Ruby の 4567 だけなので既定のままにした
ポートはそれぞれの設定ファイル（`apps/nuxt/nuxt.config.ts`、`apps/sveltekit/vite.config.js`、`apps/astro/astro.config.mjs`、`apps/react-router/vite.config.js`）に書いてある
Next.js だけ設定ファイルに開発時のポートを書く場所がないため、`apps/nextjs/package.json` の `dev` が `next dev -p 3005` になっている

`apps/nextjs` だけディレクトリ名がフレームワーク名と違う
pnpm のワークスペースでパッケージ名を `next` にすると、自分の依存の `next` と同じ名前になるためである

HMR を確かめるには、開いたまま次のファイルを書き換える
Vite 以外は、どれも「This paragraph is the one to edit when checking HMR.」の段落が、書き換えるためだけに置いてある
Vite では、`main.js` の `console.log` の行を書き換える

- Vite：`node/apps/web/main.js`
- Nuxt：`node/apps/nuxt/app.vue`
- SvelteKit：`node/apps/sveltekit/src/routes/+page.svelte`
- Next.js：`node/apps/nextjs/app/page.jsx`
- Astro：`node/apps/astro/src/pages/index.astro`
- React Router：`node/apps/react-router/app/routes/home.jsx`

届き方はフレームワークごとに違う
Vite の上の三つ（SvelteKit、Astro、React Router）は Vite の WebSocket を使い、Astro はページの書き換えに `full-reload` を、React Router は `js-update` を返す
Next.js は `/_next/hmr` に自前の WebSocket を開き、Server Component の書き換えには `serverComponentChanges` と `built` を返す
Laravel なら `laravel/resources/js/app.js` の文言を書き換えると、画面の最後の段落が読み込み直さずに変わる
SSR が効いていることは、画面の「Server-rendered at」の時刻が、読み込み直すまで変わらないことで分かる
どのページも、その時刻はサーバーで作った一つの値をハイドレーションにも渡している
ブラウザが自分で読み直す値を表に出すと、ページ自身が作ったハイドレーションの食い違いが jiyu のせいに見えるためである

Phoenix の LiveView が通っていることは、画面の「live ticks」が一秒ごとに増えることで分かる
増えるのはソケットがつながってからなので、0 のまま止まっていればソケットが断られている
Django に開発時のソケットはないため、代わりに確かめるのは画面の「events」が一秒ごとに進むことである
`ALLOWED_HOSTS` が jiyu の名前を拒んだときの案内ページを見るには、`DJANGO_ALLOWED_HOSTS=127.0.0.1` を付けて起動する
