# 登録したコマンドで起動したものだけを開発サーバーとし、定番のコマンドは preset として最初から登録しておく

## 状態

採用（[ADR 0022](0022-dev-server-identification.md) を置き換える）

## 文脈

ADR 0022 は、明示、登録に加えて、祖先のプロセスと作業ディレクトリから開発サーバーを推測するとした
推測の規則は、テストランナーの子孫、直近の親がシェルかどうか、Git の Worktree の中かどうかなど、場合ごとの判断を重ねる形になった
PoC の除外の規則と同じく、規則が一つ増えるたびに新しい例外が見つかり（ログインのコマンドが立てる認証の戻り先、エージェントのプロセスの木など）、誤りの形を変えるだけで終わらない見込みが高い

portless などの競合は、URL を付ける対象を利用者が宣言する方式で、推測を持たない（[競合の実装](../tech-notes/competitor-implementations.md)）

## 決定

開発サーバーは、登録したコマンドで起動したものに限る
待ち受けているプロセス本人か、その祖先のコマンドラインが、登録したコマンドと一致すれば、開発サーバーとみなす
祖先も見るのは、`vp run dev` と登録すれば、その下で実際に待ち受ける `vite` も開発サーバーになるようにするためである

登録は二つからなる

- **preset**：jiyu が用意する定番のコマンドの一覧で、最初から有効にする
- 利用者の登録：グローバル設定かプロジェクト設定の `dev_commands` に書いたコマンド

preset は、個別に無効にできる
プロジェクト設定に書いた登録は、チームで共有でき、承認（[ADR 0016](0016-project-approval.md)）は要さない

`jiyu run` は、登録なしで一回の起動だけを明示する手段として残す
子プロセスに目印の環境変数を渡し、デーモンは待ち受けているプロセスの環境変数でそれを見分ける

登録と一致しないものには、URL を割り当てない
`jiyu ls --all` に、登録と一致しなかったことと、そのプロセスと祖先のコマンドラインを示し、登録の仕方を案内する

## 根拠

判定が「登録と一致するか」だけになり、結果を利用者が予測できる
URL が付いた理由も付かなかった理由も、登録の一覧を見れば説明できる

テスト用のサーバーは、特別な規則なしに外れる
`cargo test` や `pnpm test` は、`cargo run` や `pnpm dev` と一致しないためである

preset を最初から有効にすることで、定番のツールを使う利用者は何も書かずに使える
想定する利用者は設定を書かされることを嫌う（[要件定義書](../requirements.md)）
preset に載っていない起動の仕方をする利用者だけが、一度登録すれば済む

## 帰結

preset に載っていないコマンドで起動した開発サーバー（`node server.js`、自作のバイナリなど）には、登録するまで URL が付かない
利用者は、`jiyu ls --all` に示されたコマンドラインを見て登録する

preset の範囲が、何もせずに使える範囲を決める
preset には、実物で起動して一致を確かめたコマンドだけを載せる（[ADR 0014](0014-framework-compat.md)）
パッケージマネージャーのように別の実行系の上で動くコマンド（Node.js で動く `pnpm` など）は、コマンドラインの読み方を実物で確かめる

JavaScript の開発サーバーを起動するコマンドは、開発に使っている Mac で実物のコマンドラインを読み、次を preset にした（[#270](https://github.com/naitokosuke/jiyu/issues/270)）

- パッケージマネージャーのスクリプト：`pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`yarn run dev`、`bun dev`、`bun run dev`
- フレームワークの CLI：`vite`、`vite dev`、`vp dev`、`next dev`、`nuxt dev`、`astro dev`、`wrangler dev`

読んだ形はパッケージマネージャーごとに違った
pnpm 12 と Bun は単体の実行ファイルで、打ったとおりの `pnpm dev` や `bun run dev` を持つ
Yarn は classic も Berry も Nix がシェバンを付けたスクリプトで、`node /nix/store/…/bin/yarn dev` として動き、スクリプトの名前まで畳むと `yarn dev` になる
npm は自分のコマンドラインの上に `npm run dev` というタイトルを書き込み、引数を一つも残さない
そのため、祖先がタイトルを書き込んでいた場合は、そのタイトルをコマンドラインとして登録と比べる
待ち受けるプロセス本人のタイトルは、これまでどおり「何を起動したか名乗らない」として扱う（[ADR 0025](0025-run-marks-outside-the-process.md)）
Puma などのタイトルは、どの preset とも一致しない

フレームワークの CLI は、`node_modules/.bin` のシムが `node …/vite/bin/vite.js dev` のように実行系にスクリプトを渡して起動するため、スクリプトの名前で比べる
パッケージマネージャーの preset にない起動の仕方（`pnpm --filter web dev`、`pnpm dev:web`、`turbo dev` など）でも、その下で動く CLI が一致する
一致するのは祖先のうち待ち受けるプロセスに最も近いものなので、`pnpm dev` が起動した Vite は `vite dev` として一致する
Wrangler は `bin/wrangler.js` が `wrangler-dist/cli.js` を子として起動し、待ち受けるのはさらにその子の `workerd` であるため、一致するのは二つ上の `wrangler dev` である

`vite` だけは、後ろに続くのがオプションだけの場合に限って一致する
Vite はサブコマンドなしで開発サーバーを起動し、前方一致では `vite build` や `vite preview` と区別できないためである
`pnpm test`、`npm run build`、`vite build`、`next build`、`vitest` などは、どの preset とも一致しない

React Router の `react-router dev` は preset にしない
CLI の実体が `@react-router/dev/bin.js` で、畳んだ名前が `bin` になり、コマンドラインから見分けられないためである
パッケージマネージャーのスクリプトとして起動すれば、そちらの preset で一致する
Nuxt 4 の `nuxi dev` は `nuxt/bin/nuxt.mjs` を起動するため、`nuxt dev` として一致する

起動への非介在の方針は、起動コマンドを変えずに使えることを保つ
変えるのは、preset にない起動の仕方をする利用者が、設定に一行を書くことだけである

一つのプロセスが複数のポートで待ち受ける場合と、短命なサーバーの扱いは、別に決める
登録したコマンドで起動したものに限ることで、ログインのコマンドが立てる認証の戻り先のような、利用者が開発サーバーとして起動していないものは対象から外れる

登録を読むのは、HTTP を話さない既知のサービス（名前とポート）に当たらなかったものだけである（[#151](https://github.com/naitokosuke/jiyu/issues/151)）
名前とポートで決まるこの除外はシステムコールを要さず、先に置くことで `postgres` や `sshd` の祖先のコマンドラインを読まずに済む
その代わり、`jiyu run` も登録したコマンドも、この除外を覆せない
覆せなくてよいのは、一つのサービスしか意味しない名前だけを一覧に載せるためであり、一覧が誤っていた場合の出口は結び付け（[ADR 0024](0024-registered-ports.md)）である

## 参照

[ADR 0009](0009-ssr-ca-env.md)、[ADR 0014](0014-framework-compat.md)、[ADR 0016](0016-project-approval.md)、[ADR 0018](0018-first-assignment-notice.md)
