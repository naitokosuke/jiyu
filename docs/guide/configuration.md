# 設定ファイル

jiyu は設定なしで動きます。
設定ファイルは、既定の振る舞いを変えたいときと、例外を指定したいときにだけ記述します。

設定ファイルには、次の二つの層があります。

* グローバル設定は、マシン全体に効きます。
* プロジェクト設定は、そのリポジトリだけに効きます ([プロジェクト設定とチームでの利用](project-config.md))。

形式は、TOML と JSON のどちらでもかまいません。
同じ場所に両方ある場合は TOML だけを使い、JSON について警告します。

## グローバル設定の置き場所

グローバル設定は、XDG の設定ディレクトリの下の `jiyu/config.toml` または `jiyu/config.json` に置きます。
macOS でも同じ規則に従います。
`XDG_CONFIG_HOME` を設定していなければ、`~/.config/jiyu/config.toml` になります。

## グローバル設定で変えられること

グローバル設定では、次の項目を変更できます。
括弧内は既定の振る舞いです。

* 割り当てる名前の TLD (`.localhost`)
* 標準ポートを使えないときの待ち受けポート (HTTP は 8480、HTTPS は 8443)
* 信頼ストアへの登録を試みないこと (試みる)
  コンテナや無人の環境で使います。
* 同一ネットワークへの公開 (無効)
* URL を初めて割り当てたときにブラウザで開くこと (開く)
* デスクトップ通知 (通知する)
* 開発サーバーのコマンドの登録 (preset に無いコマンドを開発サーバーとみなす) と、preset の個別の無効化
* 検知の無視リスト (ポート、プロセス名、パターン)
* ログの大きさの上限 (1 MB)
* プロジェクトごとの、上流へ渡す `Origin` と `Referer` の差し替え (差し替えない)

標準ポートを使えないときの待ち受けポートを変えても、アクセスする URL にポート番号が付くことはありません。

Docker が公開したポートは、既定で対象外です。
対象にするには、設定ではなく、そのディレクトリで `jiyu register <port>` を実行してポートごとに結び付けます ([ADR 0030](../adr/0030-docker-ports-by-tie.md))。
名前は、結び付けたディレクトリから組み立てます。

ログにヘッダーを書くことと、ログの保存先を変えることは、設定に置いていません。
ログにはどのヘッダーも書きません。
保存先は、状態ディレクトリの `daemon.log` に決まっています ([要件定義書の観測性](../requirements.md#観測性))。

jiyu が読まない鍵を記述してしまっても、その鍵だけが読み飛ばされ、ファイルのほかの設定はそのまま効きます。
読み飛ばした鍵は、`jiyu doctor` の `Config` の行に名前が出ます。

## いま使える鍵

実装済みの項目は次のとおりです。
記述しなかった鍵は、既定の振る舞いになります。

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

`tld` を変えると、URL の末尾が変わります。
たとえば、`https://main.shop.localhost` が `https://main.shop.test` になります。
記述できるのは `localhost`、`test`、`internal` の三つで、インターネット上のサイトが持つことのない TLD に限ります ([ADR 0032](../adr/0032-switching-the-tld.md))。
先頭のドットは、あってもなくてもかまいません。

記述しただけでは、URL は変わりません。
Root CA が証明できる TLD は、Root CA を作ったときに決まります。
ほかの TLD の名前には、どのクライアントも受理しない証明書しか出せないためです。

`jiyu doctor` の `TLD` の行が、このことを示します。
`jiyu doctor --fix` を実行すると、新しい TLD のための Root CA を作り直して信頼させ、デーモンを起動し直します。
それまでは、元の TLD の URL をそのまま使うことができます。
デーモンを起動し直したときに、割り当て済みの名前がすべて新しい TLD へ移ります。
`trust = false` を記述しているときと、`jiyu untrust` で信頼を外したときは、Root CA を作り直すだけで信頼させません。

`.test` と `.internal` は、`.localhost` と違って macOS も Chrome も自分では解決しません。
そのため、`jiyu doctor --fix` が `/etc/resolver/test` のような resolver ファイルを書き、jiyu の DNS へ向けます。
前の TLD の resolver ファイルが jiyu のものであれば、同じ実行で取り除きます。
Vite、Rails、Django の host check も、`.localhost` 以外の名前を既定では通しません。
host check に断られたときは、jiyu が示す差分を設定に加えてください。

`trust` を `false` にすると、jiyu は Root CA を信頼ストアへ登録しようとしません。
コンテナや無人の環境のように、認可を求められても答える人がいない場所で使います。
この場合、`jiyu init` は登録について尋ねずに次の項目へ進みます。
`jiyu trust` は登録せず、この設定を示して失敗を返します。

URL と HTTPS はそのまま使うことができ、ブラウザやクライアントは警告を経由してアクセスします。
この状態は、自分で選んだ未信頼として扱われます。
`jiyu doctor` の `Trust` の行には示されますが、通知はせず、`jiyu doctor --fix` も登録を勧めません。

この設定が効くのは、この行が記述されている間だけで、jiyu はどこにも記録しません。
行を消せば、既定に戻ります。
既定に戻ると、未信頼の Root CA は `jiyu doctor --fix` で直す縮退として示されます。
すでに信頼されている Root CA を取り除くには、`jiyu untrust` を使います。

`lan` を `true` にすると、割り当てた URL を同じネットワークの別の端末から `.local` の名前で開けるようになります ([同じネットワークの別の端末から開く](lan.md))。
デーモンは数秒のうちに公開を始めます。
`false` に戻すか行を消すと、公開を止めます。

`logs.max_size` は、`B`、`KB`、`MB`、`GB` を付けた整数で記述します。
大文字小文字と空白は自由で、`"512kb"` も `"512 KB"` も同じ意味です。
小数は記述できないため、1.5 MB は `"1536 KB"` と記述します。

ログがこの大きさを超えると、中身を `daemon.log.1` へ移して `daemon.log` を空にします。
残るのは現在のログと一つ前のログの二つで、ディスク上の大きさはこの上限の二倍までになります。
日付が古いというだけで、ログを消すことはしません。
数日前に始まった不調を `jiyu logs` で追えることの方が、大切だからです。

既定の 1 MB は、現在記録している量 (一日あたり 70 KB ほど) なら、およそ二週間分です。
デーモンは五分おきに大きさを確認します。
そのため、上限を変えても再起動は必要なく、次に確認するときから効きます。

`logs.requests` を `true` にすると、プロキシが運んだリクエストを一行ずつログに書きます。
既定の `false` でも、運べなかったリクエストと、開発サーバーがエラーで答えたリクエストは書きます。
うまくいったリクエストまで書くのは、どこにも失敗が出ないのに画面がおかしいときです。
一つの画面の読み込みは百を超えるリクエストになり、読み込み 50 回ほどで 1 MB に届きます。
そのため、`true` にする間は `max_size` もあわせて引き上げてください。

`logs.rewrites` を `true` にすると、`Origin` や `Referer` を差し替えたリクエストを一行ずつログに書きます。
ブラウザが送った値と上流へ渡した値を並べて書くため、どの名前のどのリクエストが何に変わったかを `jiyu logs` で確認できます。
既定の `false` でも、同じ変換を受けるリクエストのうち最初の一つは書きます。
そのため、差し替えが効いていることは設定なしで確認できます。
スタイルシートやフォント、画像、通常の遷移のすべてで、ログが埋まることもありません。

設定は読み直されるため、どちらの鍵も `true` にすれば、その次のリクエストからログに出ます。
差し替えを設定しているかどうかと、この鍵が効いているかどうかは、`jiyu doctor` の `Origin rewrite` の行で確認できます。

プロジェクトごとの設定も記述できます。
開発用の API が特定のオリジンしか受け付けない場合は、上流へ渡す `Origin` と `Referer` を固定の値に差し替えます。

```toml
[projects.shop.rewrite]
origin = "http://localhost:1111"
referer = "http://localhost:1111/"   # API が Referer も見る場合だけ
```

鍵はプロジェクトの名前です。
プロジェクトの名前は、URL の TLD の一つ手前のラベルで、通常はリポジトリ名です。
一つ記述すれば、そのプロジェクトのすべての worktree に効きます。
`shop.localhost` も `fix-cart.shop.localhost` も対象になります。

この設定をプロジェクト設定ではなくグローバル設定に記述するのは、[承認](project-config.md#承認)が守る対象が、clone で手元に入る他人の設定だからです ([ADR 0016](../adr/0016-project-approval.md))。
自分の設定ファイルに自分で記述した値は、承認の対象になりません。
そのため、`jiyu setup` を待たずに使うことができます。
チームで共有したいときは、プロジェクト設定に API ごとに記述して承認してください ([Origin の書き換えと CORS の許可ヘッダー](project-config.md#origin-の書き換えと-cors-の許可ヘッダー))。
両方に記述してある場合は、グローバル設定の方が先に効きます。

jiyu は、上流が返した `Access-Control-Allow-Origin` を、ブラウザが実際に使っているオリジンへ書き戻し、`Vary: Origin` を足します。
`Access-Control-Allow-Credentials` はそのまま通すため、ブラウザ側の CORS は壊れません。
`Origin` も `Referer` も持たない要求 (curl やサーバー間の通信) と、WebSocket の昇格は、そのまま通します。

差し替えが働くのは、jiyu 自身が配っている名前のページからの要求に限ります。
そのページも、要求先と同じプロジェクトの名前であることを求めます。
`*.localhost` はどのサイトからでも到達でき、証明書も信頼されています。
外部のページからの要求にまで API が期待するオリジンを名乗ると、その応答を相手に読ませてしまいます。
どこから来た要求かは、`Origin` があれば `Origin` で、無ければ `Referer` で判断します。
スタイルシートやフォント、画像、通常の遷移は `Referer` しか送りません。
そのため、`referer` だけを記述した設定も、これらの要求に効きます。

`origin` が `http://localhost:3000` のようにループバックのポートを名乗っている場合、jiyu はその番号も稼働中は常に確保します ([予約ポート](cors-and-auth.md#予約ポート))。
開発サーバーがその番号を先に取ると、ブラウザはその開発サーバーへ直接つながり、jiyu を通らないためです。
その場合、差し替えも効きません。
`origin` がデプロイ済みの API のドメインを名乗る場合と、ポートを持たない場合は、差し替えだけが働きます。

無視リストの `ports` と `processes` は、完全一致で比べます。
`patterns` は、開発サーバーのコマンドラインのどこかに含まれていれば当たります ([ADR 0028](../adr/0028-ignore-patterns.md))。
`*` は任意の文字の並びに当たり、ほかの文字は記述したとおりに比べます。
大文字と小文字は区別します。

比べるコマンドラインは、`jiyu ls --all` が示す形です。
プログラムはファイル名だけになり、実行系が動かすスクリプトはそのスクリプトの名前になります。
たとえば、`node /path/to/storybook.js dev -p 6006` は `storybook dev -p 6006` として比べるため、`storybook` と記述すれば当たります。
Vite や Storybook のように、どれもプロセス名が `node` になる開発サーバーを見分けるのに使います。

当たるのは、待ち受けているプロセス本人のコマンドラインだけです。
`vp run dev` のような祖先には当てません。
祖先に当てると、同じコマンドが起動したほかの開発サーバーまで外れるからです。

無視リストに当たったものは、`jiyu ls --all` に `` ignored by the config (pattern `storybook`) `` のように、当たった項目とともに出ます。
無視リストは、チームで共有するために[プロジェクト設定](project-config.md#いま書ける項目)にも記述できます。

データベースやキャッシュなどの既知のサービスは、記述しなくても対象外です。
デバッガのポート (`node --inspect` の 9229、`--inspect-brk` の 9230、worker スレッドの 6499) も、記述しなくても対象外です。
デバッガのポートは HTTP と WebSocket を話すため、応答確認を通ってしまいます。
そのままでは、`--inspect` を付けて起動した開発サーバーが二つの URL を持つことになるためです。

登録したコマンドが自分の下で起動したプロセスの、OS が選んだポート (macOS では 49152 から 65535、Linux では 32768 から 60999) も、記述しなくても対象外です。
`wrangler dev` が `workerd` とつなぐのに使うポートがこれに当たり、URL は Wrangler が示す 8787 の一つになります。
`jiyu ls --all` には、`` a port the OS picked for a process `wrangler dev` started below it `` のように出ます。
そのポートを開きたい場合は、[結び付け](commands.md#jiyu-register-port-json)で URL を得てください。

最初から登録してある preset は、次のとおりです。

* JavaScript のコマンド
  * `vp run dev`、`pnpm dev`、`pnpm run dev`、`npm run dev`、`yarn dev`、`yarn run dev`、`bun dev`、`bun run dev`
  * `vite`、`vite dev`、`vp dev`、`next dev`、`nuxt dev`、`astro dev`、`wrangler dev`
* そのほかのコマンド
  * `cargo run`、`go run`、`python -m http.server`、`uvicorn`、`python -m uvicorn`、`manage.py runserver`、`php artisan serve`

`vite` だけは、後ろに続くのがオプションだけのときに限って当たります。
`vite build` や `vite preview` には当たりません。
どのコマンドをどう確認したかは、[フレームワークとの互換](frameworks.md#起動のコマンド)で説明しています。
プロジェクト設定 (リポジトリの直下の `jiyu.toml`) にも、`dev_commands` を記述できます。

別の実行系の上で動くコマンドは、実行系とスクリプトのパスを読み飛ばし、スクリプトの名前で比べます。
`yarn dev` は `node /path/to/bin/yarn dev` として、`vite` は `node /path/to/vite/bin/vite.js` として動きます。
同じく、`uvicorn` や `gunicorn`、`flask` などの Python のコマンドは `python /path/to/bin/uvicorn main:app` として動きます。
そのため、記述するのは `uvicorn` や `flask run` でかまいません。

npm のように、自分のコマンドラインをタイトルで書き換える祖先は、そのタイトル (`npm run dev`) で比べます。
プロジェクトの中のスクリプトは、拡張子を含む名前で比べます。
Django の `manage.py runserver` はこの形で preset に入っているため、記述する必要はありません。
`python -m` と `python -c` の後ろはスクリプトではないため、読み飛ばしません。
`python -m uvicorn` で起動する場合は、そのまま `python -m uvicorn` と記述してください。

デーモンは、設定ファイルが変わると読み直すため、再起動は必要ありません。
ただし、開発サーバーの登録は、そのあとに起動した開発サーバーから効きます。
待ち受けポートと予約ポートは、起動時に一度だけ使います。
これらを変えた場合は、`jiyu daemon stop && jiyu daemon start` で反映してください。
無視リストは、それ以降に検知した開発サーバーに効きます。
すでに URL を割り当てた開発サーバーには、起動し直したときに効きます。

鍵の綴りを誤った場合は、その鍵だけが読み飛ばされ、ほかの設定はそのまま効きます。
読み飛ばした鍵は、`jiyu doctor` の `Config` の行とデーモンのログに名前が出ます。

値の側が読めない場合は、ファイル全体を読むことができません。
`max_size = 1048576` のように単位が無い場合や、TOML として壊れている場合が、これに当たります。
このとき、デーモンは最後に読めた設定を使い続け、`jiyu doctor` が誤りの箇所を示します。
誤りを直して保存すれば、デーモンが読み直します。
