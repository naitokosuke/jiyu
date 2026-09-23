# フレームワークとの互換

jiyu を通すと、開発サーバーが受け取る Host ヘッダーは `main.shop.localhost` のような jiyu の名前になる
多くのフレームワークは DNS リバインディング対策として Host ヘッダーを許可リストと照らし合わせ、載っていない名前を拒否する

`.localhost` の名前は、Vite と Django の既定の許可リストを通る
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
  Rails の Puma と同じ形だが、祖先に登録済みのコマンドがあれば jiyu はそちらを見るので、`vp run dev` の下で起動するかぎり `jiyu run` は要らない
  単体で `pnpm dev` のように起動すると `jiyu ls --all` に「名乗らない」プロセスとして出るので、そのときは `jiyu run` を付ける（[ADR 0025](../adr/0025-run-marks-outside-the-process.md)）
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
  `php artisan serve` は登録されたコマンドではなく、待ち受ける子プロセスを `public/` で動かすため、URL を得るには `jiyu run` で起動し、名前は `public.<branch>.<repo>` になる（#147）
- Laravel の Vite（同上）：一つのアプリが開発サーバー二つになる形
  Laravel では画面を配るのが PHP、資材と HMR を配るのが Vite で、jiyu はそれぞれに別の名前を割り当てる
  画面の `@vite` は `public/hot` に書かれた origin をそのまま `src` にするため、既定では `http://[::1]:5174` を指し、https の画面では混在コンテンツとしてブラウザに止められる
  jiyu の名前を使わせるには、Vite 側に `server.origin` でその名前を教える（jiyu は自分が割り当てた名前を開発サーバーに伝えないため、書き下すことになる。#148）
  それだけでは足りず、`server.cors` も足す
  laravel-vite-plugin は `server.origin` をアプリ側の origin と読んで `server.cors.origin` をそこから作るため、`server.origin` を設定すると Vite が許すのは自分自身の名前だけになり、画面の名前からの読み込みが CORS で断られる
  二つの名前は必ず別であり、画面は必ず cross-origin の呼び出し元になる
  両方を足した状態で、資材は jiyu を通って届き、HMR の更新もブラウザに届く（`playground/laravel/vite.config.js` に理由つきで書いてある）
- FastAPI（0.141.1、uvicorn 0.51.0）：画面の表示、WebSocket の往復、Server-Sent Events が書かれたとおりの間隔で届くこと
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

## 未検証のもの

次のフレームワークは、まだ jiyu を通して確かめていない

- Phoenix、Django

未検証のフレームワークでも、Host ヘッダーの検査を通れば動く見込みが高い
動かない場合は、`jiyu ls --all` と `jiyu doctor` の出力を添えて報告してほしい
