# フレームワークとの互換

jiyu を通すと、開発サーバーが受け取る Host ヘッダーは `main.shop.localhost` のような jiyu の名前になります。
多くのフレームワークは、DNS リバインディング対策として Host ヘッダーを許可リストと照合し、載っていない名前を拒否します。

`.localhost` の名前は、Vite と Django の既定の許可リストを通過します。
Django では、`DEBUG` が真で `ALLOWED_HOSTS` が空のときの既定値は `[".localhost", "127.0.0.1", "[::1]"]` です。
先頭のドットは「その名前で終わるものすべて」を意味するため、ラベルがいくつあっても通過します (`django.utils.http.is_same_domain`)。
ただし、プロジェクトが許可リストを独自に設定している場合は、jiyu の名前が拒否されることがあります。

Rails は例外で、既定のままでは jiyu の名前をすべて拒否します。
開発時の既定値に `".localhost"` は含まれていますが、Rails では先頭のドットが「ラベル 1 つ」を意味します (`/\A(?:[a-z0-9-]+\.)?localhost\z/`)。
jiyu の名前は必ず 2 つ以上のラベルを持つため、この既定値を通過しません。
拒否されたときは、案内ページと `jiyu doctor` に、追加すべき設定の行が表示されます。

## 拒否されたときの案内

開発サーバーがホストの検査で拒否したことを jiyu が判別すると、ブラウザには拒否の応答の代わりに案内ページを返します。
案内ページには、どのフレームワークのどの設定が拒否したかと、設定ファイルに加える変更が差分として表示されます。
jiyu はプロジェクトのファイルを書き換えないため、差分を確認して自分で設定ファイルに反映してください。

判別できるのは、次の拒否です。

* Vite 6.0.9 以降の `server.allowedHosts` (`vite.config.ts` など)
* webpack-dev-server の `allowedHosts` (`webpack.config.js`)
* Rails の `config.hosts` (`config/environments/development.rb`)
* Django の `ALLOWED_HOSTS` (`settings.py`)

案内ページを返すのは、ページの読み込みに対してだけです。
スクリプトや `fetch` には、開発サーバーの応答をそのまま返します。

Django の拒否を判別できるのは、`DEBUG` が真のときだけです。
Django が応答に `ALLOWED_HOSTS` という設定の名前を書くのは、`DEBUG` が真の場合だけだからです。
`DEBUG` が偽なら本文は `Bad Request (400)` の 1 行になり、何が拒否したのかを示すものが残りません。
開発時の既定は `DEBUG = True` なので、これは実用上の制限ではありません。

## ブラウザを開かない場合

案内ページを見るのは、ブラウザで URL を開いた人だけです。
エージェントが URL を使う場合や、要求がテストの fetch から来た場合は、誰も案内ページを見ません。
そのため jiyu は拒否を記憶しておき、`jiyu doctor` の `Host check` の行と、`jiyu ls` の行末にも表示します。
`jiyu doctor` には、書き足す設定の差分も添えます。
エージェントやテストから使う場合は、`jiyu doctor` で差分を確認してください。

記憶しておくのは、その名前宛ての要求が拒否以外の応答を受け取るまでです。
設定を書き足して開発サーバーを起動し直せば、次の要求で表示は消えます。
デーモンを起動し直す必要はありません。

## WebSocket の Origin の検査

ホストの許可リストとは別に、WebSocket の `Origin` を検査するフレームワークがあります。
Rails の Action Cable、Django Channels、Phoenix、Tornado が、これに当たります。
これらの開発時の既定値が名前として持つのは、`http://localhost:<port>` と loopback のアドレスだけです。
jiyu の https の名前は既定値に含まれないため、ハンドシェイクが拒否されます。

このときに返るのは 403 か 404 で、その本文は誰の目にも触れません。
案内ページに差し替える相手が無く、ブラウザに残るのは閉じたソケットだけです。
そのため jiyu は、jiyu 自身が配っているページから開かれたハンドシェイクが 403 か 404 で終わったことを記憶します。
記憶した内容は、`jiyu doctor` の `WebSocket` の行と `jiyu ls` の行末に表示します。

表示するのは観測した結果だけで、どのフレームワークが拒否したかは表示しません。
拒否の応答に本文が無いため、フレームワークを判別する手がかりが無いからです。
表示する内容は次のとおりです。

* どの名前のハンドシェイクが 101 にならず、何が返ったか
* 最初に確認すべきものとしての Origin の許可リスト
* 実機で確認した例としての Rails の `config.action_cable.allowed_request_origins`

この表示が出たら、まず使用しているフレームワークの Origin の許可リストを確認してください。

実機で確認したのは、Rails の 404 と Phoenix の 403 です。
どちらもこの表示になり、設定を追加して起動し直すと表示が消えました。

表示が消えるのは、同じ名前のハンドシェイクが次に 101 になったときです。
ページの要求が通っても、表示は消えません。
ホストの検査と Origin の検査は別の設定であり、ページ側を直しても WebSocket は拒否されたままだからです。

## 検証済みのもの

リポジトリの `playground` で、jiyu を通して次のフレームワークを確認しました。
括弧内は、確認した版です。

* Vite (Vite+ の `vp run dev`) では、画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
* Next.js (16.3.5、React 19.3.0、Turbopack) では、SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
  開発時の名前の検査は、`/_next` と `/__nextjs` への要求にだけかかります。
  既定の許可リストは、`**.localhost` を含みます (`next/dist/server/lib/router-utils/block-cross-site-dev.js`)。
  `**` は複数のラベルに一致するため、jiyu の名前はそのまま通過します。
  この既定値は `allowedDevOrigins` で置き換えられるのではなく、後ろに追加されるだけなので、設定で締め出されることもありません。
  `request.url` と `request.nextUrl` は、jiyu の名前を持ちません (後述の「開発時の絶対 URL」)。
  `next dev` は待ち受ける側の子プロセスを作り、その子がプロセス名を `next-server (v16.3.5)` に書き換えます。
  そのため、子プロセスは何を起動したかを自分では名乗りません。
  Rails の Puma と同じ形ですが、祖先に登録済みのコマンドがあれば、jiyu はそちらを参照します。
  親の `next dev` が preset なので、`pnpm dev` でも `vp run dev` でも `jiyu run` は必要ありません (後述の「起動のコマンド」)。
  ソケットを持つのは子プロセスだけなので、二重に表示されることはありません (#130)。
* Nuxt (4.5.2) では、SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
* SvelteKit (2.70.3、Svelte 5.57.1、Vite 7.3.6) では、SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
  素の Vite と同じく、既定の `allowedHosts` が jiyu の名前を通すため、設定を追加する必要はありません。
  ただし開発時に限り、アプリが参照する `event.url` の scheme は `https` ではなく `http` になります (後述の「開発時の絶対 URL」)。
* Astro (5.18.2、Vite 6.4.3) では、SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
  Vite の上で動作するため、既定の `allowedHosts` をそのまま受け継ぎ、設定を追加する必要はありません。
  `.astro` のページを書き換えたときに届くのは `full-reload` で、差分を適用するのではなく画面を読み込み直します。
  `Astro.url` の scheme も、開発時に限り `http` になります (後述の「開発時の絶対 URL」)。
* Remix (React Router 7.18.4、Vite 7.3.6、React 19.3.0) では、SSR した画面の表示、HMR の WebSocket、ファイルの変更の反映を確認しました。
  Remix は React Router 7 として開発が続いているため、確認したのは React Router 7 です (`playground/node/apps/react-router`)。
  React Router も Vite の上で動作するため、設定を追加する必要はありません。
  ファイルを書き換えると、React Router 自身の `react-router:hmr` と Vite の `js-update` が続けて届きます。
  `request.url` の scheme も、開発時に限り `http` になります (後述の「開発時の絶対 URL」)。
* Rails (7.2.3) では、画面の表示と Action Cable の WebSocket を確認しました。
  画面は既定のままではすべて拒否されるため、`config.hosts` を追加する必要があります。
  同じ名前のページから開いたソケットであれば、Action Cable は `allow_same_origin_as_host` の既定値と jiyu の `X-Forwarded-Proto: https` によって通します。
  別の jiyu の名前から開いたソケットは `404 Page not found` で拒否されるため、`config.action_cable.allowed_request_origins` も追加してください (`playground/rails/server.rb` に理由とともに記述してあります)。
  Puma がプロセスのタイトルを書き換えるため、URL を得るには `jiyu run -- <command>` で起動してください ([ADR 0025](../adr/0025-run-marks-outside-the-process.md))。
* Laravel (12.69.2、PHP 8.4.25、Vite 7.3.6、laravel-vite-plugin 2.1.0) では、SSR した画面の表示、Vite が配る資材の読み込み、HMR を確認しました。
  Laravel には、Host の検査がどこにもありません。
  `php artisan serve` が内部で動かす PHP 組み込みサーバーは許可リストを持たず、Laravel の既定のミドルウェアにも許可リストはありません。
  そのため、jiyu の名前はそのまま通過します。
  `url()` と `route()` が `https://` を返すかどうかは、`TrustProxies` の設定によります。
  `trustProxies(at: '*')` を追加すれば、`https://` を返します。
  追加しないと、ブラウザが https で開いている画面に `http://` の絶対 URL を返します (結果は SvelteKit と同じですが、Laravel には設定があります)。
  jiyu は `X-Forwarded-Port` を送らないため、ポートは scheme の既定値になり、`url()` に開発サーバーのポートは出力されません。
  起動は `php artisan serve` のままで問題なく、`php artisan serve` は preset です。
  待ち受けるのは、`artisan serve` が `public/` で動かす PHP 組み込みサーバーです。
  ただし名前は、そのディレクトリではなく、`php artisan serve` を実行したプロジェクトのディレクトリから取ります ([ADR 0017](../adr/0017-url-naming.md)、#147)。
* Laravel の Vite (版は同上) は、1 つのアプリが 2 つの開発サーバーになる形です。
  Laravel では、画面を配るのが PHP、資材と HMR を配るのが Vite で、jiyu はそれぞれに別の名前を割り当てます。
  2 つともプロジェクトのディレクトリから名前を取るため、後から検知された方が連番のサフィックスを持ちます ([ADR 0017](../adr/0017-url-naming.md))。
  画面の `@vite` は、`public/hot` に書かれた origin をそのまま `src` に使用します。
  そのため既定では `http://[::1]:5174` を指し、https の画面では混在コンテンツとしてブラウザにブロックされます。
  jiyu の名前を使わせるには、Vite 側の `server.origin` でその名前を指定します。
  2 つの名前の割り当てと到達は、この設定に左右されません。
  この設定が変えるのは、画面が別の名前の資材を読み込むことができるかどうかです。
  Rails の `config.hosts` と同じく、フレームワークがプロキシ経由で動作するために追加する設定であり、jiyu がこのファイルを書き換えることはありません。
  名前は、`jiyu run` が `JIYU_URL` で渡します。
  そのため `origin: process.env.JIYU_URL` と記述すれば、ブランチや worktree を変えても正しい名前になります ([ADR 0027](../adr/0027-run-tells-the-assigned-name.md)、#148)。
  jiyu を使わない環境では `JIYU_URL` が未定義になり、Vite は自分の既定の origin に戻ります。
  ただし `server.origin` だけでは足りず、`server.cors` も追加する必要があります。
  laravel-vite-plugin は `server.origin` をアプリ側の origin と解釈し、そこから `server.cors.origin` を作成します。
  そのため `server.origin` を設定すると、Vite が許可するのは自分自身の名前だけになり、画面の名前からの読み込みが CORS で拒否されます。
  2 つの名前は必ず別であり、画面は必ず cross-origin の呼び出し元になります。
  両方を追加した状態で、資材は jiyu を通って届き、HMR の更新もブラウザに届きます (`playground/laravel/vite.config.js` に理由とともに記述してあります)。
* FastAPI (0.141.1、uvicorn 0.51.0) では、画面の表示と WebSocket の往復を確認しました。
  Server-Sent Events が記述したとおりの間隔で届くことも確認しました。
* Django (5.2.17、Python 3.14.7) では、画面の表示、Server-Sent Events、POST、`ALLOWED_HOSTS` が拒否したときの案内ページを確認しました。
  既定のままで jiyu の名前が通過するため、設定を追加する必要はありません。
  Django は、開発時に常時接続のソケットを持ちません。
  HMR もライブリロードも Django には無く、プロキシがアップグレードする接続がありません。
  追加が必要になるのは別の設定で、`SECURE_PROXY_SSL_HEADER = ("HTTP_X_FORWARDED_PROTO", "https")` です。
  この設定が無いと、`request.is_secure()` が偽になります。
  その結果、`request.build_absolute_uri()` は https で開いている画面に `http://` の URL を返します。
  POST も `403 CSRF verification failed. Origin checking failed` で拒否されます。
  ブラウザが送る `Origin: https://<名前>` と、Django が `is_secure()` から組み立てる `http://<名前>` が食い違うためです (`playground/django/manage.py` に理由とともに記述してあります)。
  起動は `python manage.py runserver` のままで問題なく、`manage.py runserver` は preset です。
* Phoenix (1.8.14、LiveView 1.2.12、Bandit 1.12.5、Elixir 1.18.5、Erlang/OTP 28) では、LiveView の dead render、LiveView の WebSocket、`check_origin` が拒否したときの `jiyu doctor` の表示を確認しました。
  Phoenix には、ホストの許可リストに当たるものが無く、どの `Host` でもページを返します。
  WebSocket の `check_origin` は、既定値が `true` です。
  これは「エンドポイント自身の `:url` のホスト」だけを意味するため、jiyu の名前はすべて 403 で拒否されます。
  `check_origin: ["//*.localhost"]` を追加すると通過します。
  `//*.` の形は `String.ends_with?/2` で比較されるため、Rails の `".localhost"` と異なり、ラベルの数を問いません。
  そのため、別の jiyu の名前から開いたソケットも一度に通過します。
  `mix phx.new` が生成する `config/dev.exs` には `check_origin: false` が記述されているため、生成したままのアプリケーションは何も追加せずに通過します。
  `mix phx.server` はまだ preset ではないため、起動は `jiyu run` で明示するか、`dev_commands` に登録してください。
  確認したのは、`jiyu run -- elixir server.exs` です。
  `elixir` は `exec` で `beam.smp` に置き換わるため、`jiyu run` が残した目印は、待ち受けるプロセスそのものを指します。
  以前は、`jiyu register <port>` しか効きませんでした。
  BEAM のプロセスはどれも `beam.smp` という名前で動作し、登録したコマンドや `jiyu run` の目印を参照する前に、その名前で検知の対象から外されていたためです ([#146](https://github.com/naitokosuke/jiyu/issues/146))。
* Bun の `Bun.serve` では、応答の転送を確認しました。
* Rust、Go、Ruby、Python の標準的な HTTP サーバーでは、応答の転送を確認しました。
* 開発サーバーを止めてから起動し直したときの案内ページと、起動を検知した時点での自動の読み込み直しも確認しました。

## 開発時の絶対 URL

jiyu を通すと、ブラウザは `https://<名前>` で画面を開きます。
開発サーバーには、Host にその名前が、`x-forwarded-proto` に `https` が届きます。
それでも、アプリが「この要求の URL」として受け取る値の scheme と Host が両方とも正しいフレームワークは、以下で説明する 4 つの中にはありませんでした。
Nuxt の `useRequestURL` は測定していません (Nitro は `x-forwarded-proto` を読み取ります)。

SvelteKit の `event.url`、Astro の `Astro.url`、React Router の `request.url` は、Host は名前のままですが、scheme が `http` になります。
いずれも Vite の上で動作する開発サーバーで、scheme の判定に `x-forwarded-proto` を参照しないためです。
SvelteKit と Astro は Vite 自身に https を設定したかを参照し、React Router はソケットが暗号化されているかを参照します。

Next.js は逆で、`request.url` と `request.nextUrl` の scheme は、`x-forwarded-proto` を読み取って `https` になります。
しかし authority は Host ではなく、開発サーバー自身の `localhost:<port>` になります。
その結果、jiyu 越しに返るのは `https://localhost:3005/…` という、どこにも存在しない URL です。

影響を受けるのは、この値から絶対 URL を組み立てるコードだけです。
相対パスの `redirect` やリンクは、どのフレームワークでも影響を受けません。
名前が必要なときは、Host ヘッダーを読み取ってください。
Next.js では、`headers()` の `host` を使用します (`playground/node/apps/nextjs/app/url/route.js` が両方の値を並べて返します)。

この問題は、jiyu の側で直すことができません。
どのフレームワークもプロジェクトのファイルを書き換えなければ変わらず、jiyu はプロジェクトのファイルを書き換えないためです。

## 起動のコマンド

JavaScript の開発サーバーは、プロジェクトの普段のコマンドで起動すれば URL が付きます。
次のコマンドは preset で、記述しなくても登録されています ([ADR 0023](../adr/0023-registered-dev-commands.md))。

| 種類 | コマンド |
| --- | --- |
| パッケージマネージャーのスクリプト | `pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`yarn run dev`、`bun dev`、`bun run dev`、`vp run dev` |
| フレームワークの CLI | `vite`、`vite dev`、`vp dev`、`next dev`、`nuxt dev`、`astro dev`、`wrangler dev` |

jiyu はプロセスの祖先も参照するため、どちらか一方に一致すれば十分です。
たとえば `pnpm --filter web dev` や `turbo dev` のように preset に無いコマンドで起動しても、その下で Vite や `next dev` が動作していれば URL が付きます。
`vite` は、後ろに続くのがオプションだけのときに限って一致します。
`vite build` や `vite preview` には一致しません。
`pnpm test` や `npm run build` のようなテストとビルドのコマンドは、いずれにも一致しません。

確認した環境は次のとおりです ([#270](https://github.com/naitokosuke/jiyu/issues/270))。

* パッケージマネージャーは、pnpm 12.9.0、npm (Node.js 24.20.0 と 26.13.0 に付属のもの)、Yarn 1.22.22 と 4.18.1、Bun 1.4.4 で確認しました。
* フレームワークは、`playground/node` の Vite、Vite+、SvelteKit、Next.js、Nuxt、Astro、React Router で確認しました。
* Wrangler (4.156.0) は playground に無いため、開発に使用している Mac で動作していた `wrangler dev` の祖先を読み取って確認しました。

`wrangler dev` は、Wrangler が表示する 8787 のほかに、デバッガの 9230 と、`workerd` と接続するために OS に選ばせた 5 つのポートを開きます。
URL が付くのは、8787 の 1 つだけです。
ほかのポートは、`jiyu ls --all` にデバッガのポートと内部のポートとして表示されます ([#274](https://github.com/naitokosuke/jiyu/issues/274))。

React Router の `react-router dev` は、単体では preset に一致しません。
CLI の実体が `bin.js` という名前のスクリプトで、コマンドラインからは `react-router dev` だと判別できないためです。
`pnpm dev` のように、パッケージマネージャーのスクリプトとして起動してください。

## ここに出てこないフレームワーク

`docs/requirements.md` が名前を挙げるフレームワークは、すべて jiyu を通して確認しました。
ここに出てこないフレームワークは未確認ですが、Host ヘッダーの検査を通過すれば動作する見込みが高いです。
動作しない場合は、`jiyu ls --all` と `jiyu doctor` の出力を添えて報告してください。
