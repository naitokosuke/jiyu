# 設定ファイル

jiyu は設定なしで動く
設定ファイルは、既定の振る舞いを変えたいときと、例外を指定したいときにだけ書く

設定ファイルは二つの層に分かれる

- グローバル設定は、マシン全体に効く
- プロジェクト設定は、そのリポジトリだけに効く（[プロジェクト設定とチームでの利用](project-config.md)）

形式は TOML と JSON のどちらでもよい
同じ場所に両方ある場合は TOML だけを使い、JSON について警告する

## グローバル設定の置き場所

グローバル設定は、XDG の設定ディレクトリの下の `jiyu/config.toml` または `jiyu/config.json` に置く
macOS でも同じ規則に従い、`XDG_CONFIG_HOME` を設定していなければ `~/.config/jiyu/config.toml` になる

## グローバル設定で変えられること

括弧内は既定の振る舞いである

- 割り当てる名前の TLD（`.localhost`）
- 標準ポートを使えないときの待ち受けポート（HTTP は 8480、HTTPS は 8443）
- 信頼ストアへの登録を試みないこと（試みる）
  コンテナや無人の環境で使う
- 同一ネットワークへの公開（無効）
- URL を初めて割り当てたときにブラウザで開くこと（開く）
- デスクトップ通知（通知する）
- 開発サーバーのコマンドの登録（preset にないコマンドを開発サーバーとみなす）と、preset の個別の無効化
- 検知の無視リスト（ポート、プロセス名、パターン）
- ログの大きさの上限（1 MB）
- プロジェクトごとの、上流へ渡す `Origin` と `Referer` の差し替え（差し替えない）

標準ポートを使えないときの待ち受けポートを変えても、アクセスする URL にポート番号が付くことはない

Docker が公開したポートは既定で対象外であり、設定ではなく、そのディレクトリで `jiyu register <port>` を実行してポートごとに対象にする（[ADR 0030](../adr/0030-docker-ports-by-tie.md)）
名前は、結び付けたディレクトリから組み立てる

ログにヘッダーを書くことと、ログの保存先を変えることは、設定に置かない
ログはどのヘッダーも書かず、保存先は状態ディレクトリの `daemon.log` に決まっている（[要件定義書の観測性](../requirements.md#観測性)）

jiyu が読まない鍵を書いてしまっても、その鍵だけが読み飛ばされ、ファイルのほかの設定はそのまま効く
読み飛ばした鍵は `jiyu doctor` の `Config` の行に名前が出る

## いま使える鍵

実装済みの項目は次のとおりである
書かなかった鍵は既定の振る舞いになる

```toml
# 割り当てる名前の TLD（localhost、test、internal のいずれか）
tld = "localhost"
# URL を初めて割り当てたときにブラウザで開く
open_in_browser = true
# デスクトップ通知を出す
notifications = true
# Root CA を信頼ストアへ登録する
trust = true
# URL を同一ネットワークへ .local の名前で公開する
lan = false

# 開発サーバーとみなすコマンド（preset に加えて登録する）
dev_commands = ["ruby server.rb", "./bin/server"]
# 使わない preset
disabled_presets = ["python -m http.server"]

# 標準ポートを使えないときの待ち受けポート
[ports]
http = 8480
https = 8443

# URL を割り当てない開発サーバー
[ignore]
ports = [6006]
processes = ["storybook"]
# コマンドラインにこれを含むもの（* は任意の文字の並び）
patterns = ["storybook dev", "mock-api * --watch"]

# デーモン自身のログの大きさの上限
[logs]
max_size = "1MB"
# プロキシが運んだリクエストをすべてログに書く（既定は失敗したものだけ）
requests = false
# Origin や Referer を差し替えたリクエストをすべてログに書く（既定は変換の種類ごとに一度）
rewrites = false

# プロジェクトごとに、上流へ渡す Origin と Referer を差し替える
[projects.shop.rewrite]
origin = "http://localhost:1111"
```

`tld` を変えると、URL の末尾が変わる（`https://main.shop.localhost` が `https://main.shop.test` になる）
書けるのは `localhost`、`test`、`internal` の三つで、インターネット上のサイトが持つことのない TLD に限る（[ADR 0032](../adr/0032-switching-the-tld.md)）
先頭のドットはあってもなくてもよい

書いただけでは URL は変わらない
Root CA が証明できる TLD は作ったときに決まり、ほかの TLD の名前にはどのクライアントも受理しない証明書しか出せないためである
`jiyu doctor` の `TLD` の行がこのことを示し、`jiyu doctor --fix` が新しい TLD のための Root CA を作り直して信頼させ、デーモンを起動し直す
それまでは元の TLD の URL がそのまま使え、起動し直したときに、割り当て済みの名前がすべて新しい TLD へ移る
`trust = false` を書いているときと `jiyu untrust` で信頼を外したときは、作り直すだけで信頼させない

`.test` と `.internal` は、`.localhost` と違って macOS も Chrome も自分では解決しない
`jiyu doctor --fix` が `/etc/resolver/test` のような resolver ファイルを書き、jiyu の DNS へ向ける
前の TLD の resolver ファイルが jiyu のものであれば、同じ実行で取り除く
Vite、Rails、Django の host check も `.localhost` 以外の名前を既定では通さないため、host check に断られたときに jiyu が示す差分を設定に加える

`trust` を `false` にすると、jiyu は Root CA を信頼ストアへ登録しようとしない
コンテナや無人の環境のように、認可を求められても答える人がいない場所で使う
`jiyu init` は登録について尋ねずに次の項目へ進み、`jiyu trust` は登録せずにこの設定を示して失敗を返す
URL と HTTPS はそのまま使え、ブラウザやクライアントは警告を経由してアクセスする
これは自分で選んだ未信頼として扱われ、`jiyu doctor` の `Trust` の行に示されるが、通知はせず、`jiyu doctor --fix` も登録を勧めない
効くのはこの行が書いてある間だけで、jiyu はどこにも記録しない
行を消せば既定に戻り、未信頼の Root CA は `jiyu doctor --fix` で直す縮退として示される
すでに信頼されている Root CA を取り除くのは `jiyu untrust` である

`lan` を `true` にすると、割り当てた URL を同じネットワークの別の端末から `.local` の名前で開けるようになる（[同じネットワークの別の端末から開く](lan.md)）
デーモンは数秒のうちに公開を始め、`false` に戻すか行を消すと止める

`logs.max_size` は、`B`、`KB`、`MB`、`GB` を付けた整数で書く
大文字小文字と空白は自由で、`"512kb"` も `"512 KB"` も同じである
小数は書けないため、1.5 MB は `"1536 KB"` と書く

ログがこの大きさを超えると、中身を `daemon.log.1` へ移して `daemon.log` を空にする
残るのは現在のログと一つ前の二つで、ディスク上はこの上限の二倍までになる
日付が古いというだけでログを消すことはしない
数日前に始まった不調を `jiyu logs` で追えることの方が大切だからである

既定の 1 MB は、いま記録している量（一日あたり 70 KB ほど）ならおよそ二週間分である
デーモンは五分おきに大きさを見るため、上限を変えても再起動は要らず、次に見るときから効く

`logs.requests` を `true` にすると、プロキシが運んだリクエストを一行ずつログに書く
既定の `false` でも、運べなかったリクエストと開発サーバーがエラーで答えたリクエストは書く
うまくいったものまで書くのは、どこにも失敗が出ないのに画面がおかしいときである
一つの画面の読み込みが百を超えるリクエストになるため、`true` にする間は `max_size` もあわせて引き上げる（読み込み 50 回ほどで 1 MB に届く）

`logs.rewrites` を `true` にすると、`Origin` や `Referer` を差し替えたリクエストを一行ずつログに書く
ブラウザが送った値と上流へ渡した値を並べて書くため、どの名前のどのリクエストが何に変わったかを `jiyu logs` で確かめられる
既定の `false` でも、同じ変換を受けるリクエストのうち最初の一つは書く
差し替えが効いていることは設定なしで確かめられ、スタイルシートやフォント、画像、通常の遷移のすべてでログが埋まることもない
設定は読み直されるため、どちらも `true` にすればその次のリクエストからログに出る
差し替えを設定しているかどうかと、この鍵が効いているかどうかは、`jiyu doctor` の `Origin rewrite` の行に出る

プロジェクトごとの設定も書ける
開発用の API が特定のオリジンしか受け付けない場合、上流へ渡す `Origin` と `Referer` を固定の値に差し替える

```toml
[projects.shop.rewrite]
origin = "http://localhost:1111"
referer = "http://localhost:1111/"   # API が Referer も見る場合だけ
```

鍵はプロジェクトの名前（URL の TLD の一つ手前のラベル、通常はリポジトリ名）である
一つ書けばそのプロジェクトのすべての worktree に効く。`shop.localhost` も `fix-cart.shop.localhost` も対象になる

書く場所がプロジェクト設定ではなくグローバル設定なのは、[承認](project-config.md#承認)が守るのは clone で手元に入る他人の設定だからである（[ADR 0016](../adr/0016-project-approval.md)）
自分の設定ファイルに自分で書いた値は承認の対象にならず、`jiyu setup` を待たずに使える
チームで共有したいときは、プロジェクト設定に API ごとに書いて承認する（[Origin の書き換えと CORS の許可ヘッダー](project-config.md#origin-の書き換えと-cors-の許可ヘッダー)）
両方に書いてあれば、こちらが先に効く

jiyu は、上流が返した `Access-Control-Allow-Origin` をブラウザが実際に使っているオリジンへ書き戻し、`Vary: Origin` を足す
`Access-Control-Allow-Credentials` はそのまま通すため、ブラウザ側の CORS は壊れない
`Origin` も `Referer` も持たない要求（curl やサーバー間の通信）と WebSocket の昇格は素通しである

差し替えが働くのは、jiyu 自身が配っている名前のページからの要求に限る
`*.localhost` はどのサイトからでも到達でき、証明書も信頼されているため、外部のページからの要求にまで API が期待するオリジンを名乗ると、その応答を相手に読ませてしまう
どこから来た要求かは、`Origin` があればそれで、なければ `Referer` で判断する
スタイルシートやフォント、画像、通常の遷移は `Referer` しか送らないため、`referer` だけを書いた設定もこれらに効く

`origin` が `http://localhost:3000` のようにループバックのポートを名乗っている場合、jiyu はその番号も稼働中つねに確保する（[予約ポート](cors-and-auth.md#予約ポート)）
開発サーバーがその番号を先に取ると、ブラウザはその開発サーバーへ直接つながって jiyu を通らず、差し替えも効かないためである
`origin` がデプロイ済みの API のドメインを名乗る場合と、ポートを持たない場合は、差し替えだけが働く

無視リストの `ports` と `processes` は完全一致で比べる
`patterns` は、開発サーバーのコマンドラインのどこかに含まれていれば当たる（[ADR 0028](../adr/0028-ignore-patterns.md)）
`*` は任意の文字の並びに当たり、ほかの文字は書いたとおりに比べる。大文字と小文字は区別する
比べるコマンドラインは `jiyu ls --all` が示す形で、プログラムはファイル名だけ、実行系が動かすスクリプトはその名前になる
`node /path/to/storybook.js dev -p 6006` は `storybook dev -p 6006` として比べるため、`storybook` と書けば当たる
Vite や Storybook のように、どれもプロセス名が `node` になる開発サーバーを見分けるのに使う
当たるのは待ち受けているプロセス本人のコマンドラインだけで、`vp run dev` のような祖先には当てない
祖先に当てると、同じコマンドが起動したほかの開発サーバーまで外れるからである
無視リストに当たったものは、`jiyu ls --all` に `` ignored by the config (pattern `storybook`) `` のように、当たった項目とともに出る
無視リストは、チームで共有するために[プロジェクト設定](project-config.md#いま書ける項目)にも書ける

データベースやキャッシュなどの既知のサービスと、デバッガのポート（`node --inspect` の 9229、`--inspect-brk` の 9230、worker スレッドの 6499）は、書かなくても対象外である
デバッガのポートは HTTP と WebSocket を話すため応答確認を通ってしまい、`--inspect` を付けて起動した開発サーバーが二つの URL を持つことになるからである

登録したコマンドが自分の下で起動したプロセスの、OS の選んだポート（49152 から 65535）も、書かなくても対象外である
`wrangler dev` が `workerd` とつなぐのに使うポートがこれに当たり、URL は Wrangler が示す 8787 の一つになる
`jiyu ls --all` には `` a port the OS picked for a process `wrangler dev` started below it `` のように出る
それが開くポートであれば、[結び付け](commands.md#jiyu-register-port)で URL を得る

最初から登録してある preset は次のとおりである

- JavaScript：`vp run dev`、`pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`yarn run dev`、`bun dev`、`bun run dev`、`vite`、`vite dev`、`vp dev`、`next dev`、`nuxt dev`、`astro dev`、`wrangler dev`
- そのほか：`cargo run`、`go run`、`python -m http.server`、`uvicorn`、`python -m uvicorn`、`manage.py runserver`、`php artisan serve`

`vite` だけは、後ろに続くのがオプションだけのときに限って当たり、`vite build` や `vite preview` には当たらない
どのコマンドをどう確かめたかは[フレームワークとの互換](frameworks.md#起動のコマンド)にある
プロジェクト設定（リポジトリの直下の `jiyu.toml`）にも `dev_commands` を書ける

別の実行系の上で動くコマンドは、実行系とスクリプトのパスを読み飛ばし、スクリプトの名前で比べる
`yarn dev` が `node /path/to/bin/yarn dev` として、`vite` が `node /path/to/vite/bin/vite.js` として動くのと同じく、`uvicorn` や `gunicorn`、`flask` などの Python のコマンドは `python /path/to/bin/uvicorn main:app` として動くため、書くのは `uvicorn` や `flask run` でよい
npm のように自分のコマンドラインをタイトルで書き換える祖先は、そのタイトル（`npm run dev`）で比べる
プロジェクトの中のスクリプトは拡張子を含む名前で比べる。Django の `manage.py runserver` はこの形で preset に入っているため、書かなくてよい
`python -m` と `python -c` の後ろはスクリプトではないため読み飛ばさない。`python -m uvicorn` で起動するなら、そのまま `python -m uvicorn` と書く

デーモンは設定ファイルが変わると読み直すため、再起動は要らない
ただし、開発サーバーの登録は、そのあとに起動した開発サーバーから効く
ただし待ち受けポートと予約ポートは起動時に一度だけ使うため、`jiyu daemon stop && jiyu daemon start` で反映する
無視リストは、それ以降に検知した開発サーバーに効き、すでに URL を割り当てた開発サーバーには起動し直したときに効く

鍵の綴りを誤った場合は、その鍵だけが読み飛ばされ、ほかの設定はそのまま効く
読み飛ばした鍵は `jiyu doctor` の `Config` の行とデーモンのログに名前が出る

値の側が読めない場合（`max_size = 1048576` のように単位がない、TOML として壊れているなど）は、ファイルを読めないため、デーモンは最後に読めた設定を使い続け、`jiyu doctor` が誤りの箇所を示す
