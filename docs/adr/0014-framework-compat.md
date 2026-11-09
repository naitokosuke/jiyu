# フレームワーク互換をフレームワークごとの個別検証で担保する

## 状態

採用

## 文脈

プロキシ配下では、開発サーバーが受け取る Host と Origin が直接アクセスの場合と異なる
近年のフレームワークはこれを DNS リバインディング対策として検証し、既定で拒否する

URL を割り当てても開発サーバーが動かなければ、機能として成立しない

## 決定

主要なフレームワーク（Vite、Next.js、Rails、Phoenix など）ごとに実際の動作を検証し、必要な設定を提示する
プロキシ配下で動くことを、URL を割り当てることと同格の要件として扱う

検証の対象は、ホスト検証による拒否に加えて、HMR の WebSocket、Host と Origin のヘッダー、リダイレクトループ、コールドスタート中の滞留とする

必要な設定は、どのファイルにどう書き足せばよいかを、そのまま適用できる差分として `jiyu doctor` と案内ページに示す
jiyu はプロジェクトのファイルを書き換えない（起動への非介在）
開発サーバーがプロキシ経由のアクセスを拒否した応答（Vite のホスト検証の拒否など）を検出した場合は、その応答の代わりに、拒否されたことと差分を示す案内ページを返す

WebSocket の Origin 検証による拒否は、案内ページを持たない
ハンドシェイクが 101 にならずに終わるだけで、差し替える本文も、それを読む人もいないためである
この場合は、拒否の形（どの名前のハンドシェイクが何の状態で終わったか）だけを `jiyu ls` と `jiyu doctor` に示し、フレームワークの名前は名乗らせない
状態だけからフレームワークは判別できず、言えないことを言わないためである
示す助言はフレームワークごとではなく Origin の許可リスト一般についてのものとし、実機で確かめた例を一つ添える

## 根拠

Vite の `allowedHosts` によるプロキシ経由アクセスの拒否は、同種のツールがほぼ例外なく踏んでいる
汎用のプロキシとして透過的に振る舞うだけでは回避できず、フレームワーク側の設定か、ヘッダーの扱いを個別に合わせる必要がある

## 帰結

対応フレームワークの範囲は個別作業の量で決まり、自動的には広がらない
検証済みのフレームワークと未検証のフレームワークを区別して示す必要がある

開発サーバーを起動するコマンドも、同じ単位で確かめる（[ADR 0023](0023-registered-dev-commands.md)）
`playground/node` では、SvelteKit を `pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`bun dev`、`bun run dev` で、Vite+、Nuxt、Astro、React Router を `pnpm dev` で、Vite と Next.js を `pnpm exec` で起動し、待ち受けるプロセスと祖先のコマンドラインが preset と一致することを確かめた（[#270](https://github.com/naitokosuke/jiyu/issues/270)）
Wrangler は playground になく、開発に使っている Mac で動いていた `wrangler dev` の祖先を読んで確かめた

一つの起動が開くポートも、同じ単位で確かめる（[#274](https://github.com/naitokosuke/jiyu/issues/274)）
リポジトリの外の一時ディレクトリに Workers のプロジェクトを作り、Wrangler 4.156.0 の `wrangler dev` を既定のまま起動して、`ps` と `lsof` で読んだ
`wrangler dev` 本人は待ち受けず、その子の Node.js のプロセスが二つ、孫の `workerd` の一つが `localhost:8787` と 9230、もう一つの `workerd` が三つのポートで待ち受けた
Wrangler が利用者に示したのは `Ready on http://localhost:8787` だけで、8787 と 9230 のほかはすべて OS の選んだポートだった
修正前の jiyu は、一つの `wrangler dev` に五つの URL を割り当てた
OS の選んだポートは登録したコマンドの下のプロセスのものとして外し（[ADR 0023](0023-registered-dev-commands.md)）、9230 はデバッガのポートとして外れ、URL は 8787 の一つになる
`playground/node` の Next.js、Nuxt、Astro、Vite（SvelteKit）、Vite+ は、どれも自分で選んだ一つのポートで待ち受け、それぞれ一つの URL を持つことを同じ方法で確かめた
Next.js が待ち受けるのは `next dev` の子の `next-server` で、Nuxt、Astro、Vite の子のプロセスは TCP で待ち受けなかった

## 参照

[競合と差別化](../tech-notes/prior-art.md)
