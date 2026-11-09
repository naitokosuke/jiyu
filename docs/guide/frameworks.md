# フレームワークとの互換

jiyu を通すと、開発サーバーが受け取る Host ヘッダーは `main.shop.localhost` のような jiyu の名前になる
多くのフレームワークは DNS リバインディング対策として Host ヘッダーを許可リストと照らし合わせ、載っていない名前を拒否する

`.localhost` の名前は、Vite と Django の既定の許可リストを通る
Django の場合、`DEBUG` が真で `ALLOWED_HOSTS` が空のときの既定は `[".localhost", "127.0.0.1", "[::1]"]` で、先頭のドットは「その名前で終わるものすべて」を意味するため、ラベルがいくつあっても通る（`django.utils.http.is_same_domain`）
プロジェクトが許可リストを自分で設定している場合は、jiyu の名前が拒否されることがある

Rails は例外で、既定のままでは jiyu の名前をすべて拒否する
開発時の既定に `".localhost"` は入っているが、先頭のドットは「ラベル一つ」の意味になり（`/\A(?:[a-z0-9-]+\.)?localhost\z/`）、jiyu の名前は必ず二つ以上のラベルを持つためである
拒否されたときの案内ページと `jiyu doctor` は、そのための行を示す

## 拒否されたときの案内

開発サーバーがホストの検査で拒否したことを jiyu が見分けると、ブラウザには拒否の応答の代わりに案内ページを返す
案内ページは、どのフレームワークのどの設定が拒否したかと、設定ファイルに加える変更を差分として示す
jiyu はプロジェクトのファイルを書き換えない

見分けられるのは次の拒否である

- Vite の `server.allowedHosts`（`vite.config.ts` など）
- webpack-dev-server の `allowedHosts`（`webpack.config.js`）
- Rails の `config.hosts`（`config/environments/development.rb`）
- Django の `ALLOWED_HOSTS`（`settings.py`）

案内ページを返すのはページの読み込みに対してだけで、スクリプトや `fetch` には開発サーバーの応答をそのまま返す

Django を見分けられるのは `DEBUG` が真のときだけである
`ALLOWED_HOSTS` という設定の名前を応答に書くのがその場合だけで、`DEBUG` が偽なら本文は `Bad Request (400)` の一行になり、何が拒んだのかを示すものが残らないためである
開発時の既定は `DEBUG = True` なので、これは実用上の制限ではない

## ブラウザを開かない場合

案内ページを見るのは、ブラウザで URL を開いた人だけである
エージェントが URL を持っている場合や、要求がテストの fetch から来た場合は、誰も案内ページを見ない
そのため jiyu は拒否を覚えておき、`jiyu doctor` の `Host check` の行と `jiyu ls` の行末にも示す
`jiyu doctor` には書き足す設定の差分も添える

覚えておくのは、その名前宛ての要求が拒否以外の応答を受け取るまでである
設定を書き足して開発サーバーを起動し直せば、次の要求で表示は消える
デーモンを起動し直す必要はない

## WebSocket の Origin の検査

ホストの許可リストとは別に、WebSocket の `Origin` を検査するフレームワークがある
Rails の Action Cable、Django Channels、Phoenix、Tornado がそれで、開発時の既定が名前として持つのは `http://localhost:<port>` と loopback のアドレスだけである
jiyu の https の名前はそこに載っていないため、ハンドシェイクが断られる

このときに返るのは 403 か 404 で、その本文は誰の目にも入らない
案内ページを差し替える相手がなく、ブラウザに残るのは閉じたソケットだけである
そのため jiyu は、jiyu 自身が出しているページから開かれたハンドシェイクが 403 か 404 で終わったことを覚えておき、`jiyu doctor` の `WebSocket` の行と `jiyu ls` の行末に示す

示すのは見たままであり、どのフレームワークが断ったかは言わない
断り方に本文がない以上、フレームワークを見分ける手がかりがないからである
どの名前のハンドシェイクが 101 にならず何が返ったかを示し、最初に見るべきものとして Origin の許可リストを挙げ、実機で確かめた例として Rails の `config.action_cable.allowed_request_origins` を添える

実機で確かめたのは Rails の 404 と Phoenix の 403 で、どちらもこの表示になり、設定を足して起動し直すと消えた

表示が消えるのは、同じ名前のハンドシェイクが次に 101 になったときである
ページの要求が通っても消えない
二つの検査は別の設定であり、ページ側を直しても WebSocket は断られたままだからである

## 検証済みのもの

リポジトリの `playground` で、jiyu を通して次を確かめた
括弧内は確かめた版である

- Vite（Vite+ の `vp run dev`）：画面の表示、HMR の WebSocket、ファイルの変更の反映
- Next.js（16.3.5、React 19.3.0、Turbopack）：SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映
  開発時の名前の検査は `/_next` と `/__nextjs` への要求にだけかかり、既定の許可リストは `**.localhost` を含む（`next/dist/server/lib/router-utils/block-cross-site-dev.js`）
  `**` は複数のラベルに当たるため、jiyu の名前はそのまま通る
  この既定は `allowedDevOrigins` で置き換えられるものではなく後ろに足されるだけなので、設定で締め出されることもない
  `request.url` と `request.nextUrl` は jiyu の名前を持たない（後述の「開発時の絶対 URL」）
  `next dev` は待ち受ける側の子プロセスを作り、その子がプロセス名を `next-server (v16.3.5)` に書き換えるため、何を起動したかを自分では名乗らない
  Rails の Puma と同じ形だが、祖先に登録済みのコマンドがあれば jiyu はそちらを見る
  親の `next dev` が preset なので、`pnpm dev` でも `vp run dev` でも `jiyu run` は要らない（後述の「起動のコマンド」）
  ソケットを持つのは子だけなので、二重に出ることはない（#130）
- Nuxt（4.5.2）：SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映
- SvelteKit（2.70.3、Svelte 5.57.1、Vite 7.3.6）：SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映
  素の Vite と同じく、既定の `allowedHosts` が jiyu の名前を通すため、設定を足す必要はない
  ただし開発時に限り、アプリが見る `event.url` の scheme は `https` ではなく `http` になる（後述の「開発時の絶対 URL」）
- Astro（5.18.2、Vite 6.4.3）：SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映
  Vite の上に乗るため既定の `allowedHosts` をそのまま受け継ぎ、設定を足す必要はない
  `.astro` のページを書き換えたときに届くのは `full-reload` で、差分を当てるのではなく画面を読み込み直す
  `Astro.url` の scheme も開発時に限り `http` になる（後述の「開発時の絶対 URL」）
- Remix（React Router 7.18.4、Vite 7.3.6、React 19.3.0）：SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映
  Remix は React Router 7 として続いているため、確かめたのはそちらである（`playground/node/apps/react-router`）
  これも Vite の上に乗るため、設定を足す必要はない
  書き換えると React Router 自身の `react-router:hmr` と Vite の `js-update` が続けて届く
  `request.url` の scheme も開発時に限り `http` になる（後述の「開発時の絶対 URL」）
- Rails（7.2.3）：画面の表示、Action Cable の WebSocket
  画面は既定のままではすべて拒否されるため、`config.hosts` を足す必要がある
  Action Cable は、同じ名前のページから開いたソケットなら `allow_same_origin_as_host` の既定と jiyu の `X-Forwarded-Proto: https` によって通るが、別の jiyu の名前から開いたソケットは `404 Page not found` で断られるため、`config.action_cable.allowed_request_origins` も足す（`playground/rails/server.rb` に理由つきで書いてある）
  Puma がプロセスのタイトルを書き換えるため、URL を得るには `jiyu run -- <command>` で起動する（[ADR 0025](../adr/0025-run-marks-outside-the-process.md)）
- Laravel（12.69.2、PHP 8.4.25、Vite 7.3.6、laravel-vite-plugin 2.1.0）：SSR した画面の表示、Vite が配る資材の読み込み、HMR
  Host の検査はどこにもない
  `php artisan serve` が内側で動かす PHP 組み込みサーバーは許可リストを持たず、Laravel の既定のミドルウェアにもないため、jiyu の名前はそのまま通る
  `url()` と `route()` が `https://` を返すかどうかは `TrustProxies` 次第で、`trustProxies(at: '*')` を足せば返す
  足さないと、ブラウザが https で開いている画面に `http://` の絶対 URL を返す（SvelteKit と同じ結果だが、Laravel には設定がある）
  jiyu は `X-Forwarded-Port` を送らないため、ポートは scheme の既定になり、`url()` に開発サーバーのポートは出ない
  起動は `php artisan serve` でよく、`php artisan serve` は preset である
  待ち受けるのは `artisan serve` が `public/` で動かす PHP 組み込みサーバーだが、名前はそのディレクトリからではなく、`php artisan serve` を打ったプロジェクトのディレクトリから取る（[ADR 0017](../adr/0017-url-naming.md)、#147）
- Laravel の Vite（同上）：一つのアプリが開発サーバー二つになる形
  Laravel では画面を配るのが PHP、資材と HMR を配るのが Vite で、jiyu はそれぞれに別の名前を割り当てる
  二つともプロジェクトのディレクトリから名前を取るため、後から検知された方が連番のサフィックスを持つ（[ADR 0017](../adr/0017-url-naming.md)）
  画面の `@vite` は `public/hot` に書かれた origin をそのまま `src` にするため、既定では `http://[::1]:5174` を指し、https の画面では混在コンテンツとしてブラウザに止められる
  jiyu の名前を使わせるには、Vite 側に `server.origin` でその名前を教える
  二つの名前の割り当てと到達はこの設定によらず、この設定が変えるのは画面が別の名前の資材を読めるかどうかである
  Rails の `config.hosts` と同じく、フレームワークがプロキシ経由で動くために足す設定であり、jiyu がこのファイルを書くことはない
  名前は `jiyu run` が `JIYU_URL` で渡すため、`origin: process.env.JIYU_URL` と書けば、ブランチを変えても worktree を変えても正しい（[ADR 0027](../adr/0027-run-tells-the-assigned-name.md)、#148）
  jiyu を使わない環境では未定義になり、Vite は自分の既定の origin に戻る
  それだけでは足りず、`server.cors` も足す
  laravel-vite-plugin は `server.origin` をアプリ側の origin と読んで `server.cors.origin` をそこから作るため、`server.origin` を設定すると Vite が許すのは自分自身の名前だけになり、画面の名前からの読み込みが CORS で断られる
  二つの名前は必ず別であり、画面は必ず cross-origin の呼び出し元になる
  両方を足した状態で、資材は jiyu を通って届き、HMR の更新もブラウザに届く（`playground/laravel/vite.config.js` に理由つきで書いてある）
- FastAPI（0.141.1、uvicorn 0.51.0）：画面の表示、WebSocket の往復、Server-Sent Events が書かれたとおりの間隔で届くこと
- Django（5.2.17、Python 3.14.7）：画面の表示、Server-Sent Events、POST、`ALLOWED_HOSTS` が拒んだときの案内ページ
  既定のままで jiyu の名前が通るため、設定を足す必要はない
  開発時の生きたソケットは持たない。HMR もライブリロードも Django にはなく、プロキシが引き上げるものがない
  足すことになるのは別の設定で、`SECURE_PROXY_SSL_HEADER = ("HTTP_X_FORWARDED_PROTO", "https")` である
  これがないと `request.is_secure()` が偽になり、`request.build_absolute_uri()` は https で開いている画面に `http://` の URL を返し、POST は `403 CSRF verification failed. Origin checking failed` で断られる
  ブラウザが送る `Origin: https://<名前>` と、Django が `is_secure()` から組み立てる `http://<名前>` が食い違うためである（`playground/django/manage.py` に理由つきで書いてある）
  起動は `python manage.py runserver` でよく、`manage.py runserver` は preset である
- Phoenix（1.8.14、LiveView 1.2.12、Bandit 1.12.5、Elixir 1.18.5、Erlang/OTP 28）：LiveView の dead render、LiveView の WebSocket、`check_origin` が断ったときの `jiyu doctor` の表示
  ホストの許可リストに当たるものは Phoenix にはなく、どの `Host` でもページは返る
  WebSocket の `check_origin` は既定が `true`、つまり「エンドポイント自身の `:url` のホスト」だけを意味するため、jiyu の名前はすべて 403 で断られる
  `check_origin: ["//*.localhost"]` を足すと通る。`//*.` の形は `String.ends_with?/2` で比べられるため、Rails の `".localhost"` と違ってラベルの数を問わず、別の jiyu の名前から開いたソケットも一度に通る
  `mix phx.new` が生成する `config/dev.exs` には `check_origin: false` が書かれているため、生成したままのアプリケーションは何も足さずに通る
  起動は `jiyu run` で明示するか、`dev_commands` に登録する。`mix phx.server` はまだ preset ではないためである
  確かめたのは `jiyu run -- elixir server.exs` で、`elixir` は `exec` で `beam.smp` になりきるため、`jiyu run` が残した印は待ち受けるプロセスそのものを指す
  以前は `jiyu register <port>` しか効かなかった。BEAM のプロセスはどれも `beam.smp` という名前で動き、その名前が、登録したコマンドや `jiyu run` の印を見るより前に検知から外されていたためである（[#146](https://github.com/naitokosuke/jiyu/issues/146)）
- Bun の `Bun.serve`：応答の転送
- Rust、Go、Ruby、Python の標準的な HTTP サーバー：応答の転送
- 止めてから起動し直したときの案内ページと、起動を検知した時点での自動の読み込み直し

## 開発時の絶対 URL

jiyu を通すと、ブラウザは `https://<名前>` で画面を開き、開発サーバーには Host にその名前が、`x-forwarded-proto` に `https` が届く
それでも、アプリが「この要求の URL」として受け取る値が scheme も Host も正しかったフレームワークは、この四つにはなかった
Nuxt の `useRequestURL` は測っていない（Nitro は `x-forwarded-proto` を読む）

SvelteKit の `event.url`、Astro の `Astro.url`、React Router の `request.url` は、Host は名前のままだが scheme が `http` になる
どれも Vite の上の開発サーバーで、scheme を決めるのに `x-forwarded-proto` ではなく、Vite 自身に https を設定したか（SvelteKit と Astro）、ソケットが暗号化されているか（React Router）を見るためである

Next.js は逆で、`request.url` と `request.nextUrl` の scheme は `x-forwarded-proto` を読んで `https` になるが、authority は Host ではなく開発サーバー自身の `localhost:<port>` になる
jiyu 越しに返るのは `https://localhost:3005/…` という、どこにも存在しない URL である

影響を受けるのは、この値から絶対 URL を組み立てるコードだけである
相対パスの `redirect` やリンクは、どのフレームワークでも変わらない
名前が要るときは Host ヘッダーを読む（Next.js なら `headers()` の `host`、`playground/node/apps/nextjs/app/url/route.js` が両方を並べて返す）

jiyu に直せることではない
どれもプロジェクトのファイルを書き換えなければ変わらず、jiyu はプロジェクトのファイルを書き換えないからである

## 起動のコマンド

JavaScript の開発サーバーは、プロジェクトのいつものコマンドで起動すれば URL が付く
次のコマンドは preset で、書かなくても登録してある（[ADR 0023](../adr/0023-registered-dev-commands.md)）

- パッケージマネージャーのスクリプト：`pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`yarn run dev`、`bun dev`、`bun run dev`、`vp run dev`
- フレームワークの CLI：`vite`、`vite dev`、`vp dev`、`next dev`、`nuxt dev`、`astro dev`、`wrangler dev`

祖先も見るため、どちらか一方に当たれば足りる
`pnpm --filter web dev` や `turbo dev` のように preset にないコマンドで起動しても、その下で Vite や `next dev` が動いていれば URL が付く
`vite` は、後ろに続くのがオプションだけのときに限って当たる。`vite build` や `vite preview` には当たらない
`pnpm test` や `npm run build` のようなテストとビルドのコマンドは、どれにも当たらない

確かめたのは次のとおりである（[#270](https://github.com/naitokosuke/jiyu/issues/270)）

- パッケージマネージャー：pnpm 12.9.0、npm（Node.js 24.20.0 と 26.13.0 に付属のもの）、Yarn 1.22.22 と 4.18.1、Bun 1.4.4
- フレームワーク：`playground/node` の Vite、Vite+、SvelteKit、Next.js、Nuxt、Astro、React Router
- Wrangler（4.156.0）：playground にはなく、開発に使っている Mac で動いていた `wrangler dev` の祖先を読んだ

`wrangler dev` は、Wrangler が示す 8787 のほかに、デバッガの 9230 と、`workerd` とつなぐために OS に選ばせた五つのポートを開く
URL が付くのは 8787 の一つで、ほかは `jiyu ls --all` にデバッガのポートと内部のものとして出る（[#274](https://github.com/naitokosuke/jiyu/issues/274)）

React Router の `react-router dev` は、単体では preset に当たらない
CLI の実体が `bin.js` という名前のスクリプトで、コマンドラインからそれと分からないためである
`pnpm dev` のようにパッケージマネージャーのスクリプトとして起動すれば当たる

## ここに出てこないフレームワーク

`docs/requirements.md` が名前を挙げるフレームワークは、すべて jiyu を通して確かめた
ここに出てこないものは確かめていないが、Host ヘッダーの検査を通れば動く見込みが高い
動かない場合は、`jiyu ls --all` と `jiyu doctor` の出力を添えて報告してほしい
