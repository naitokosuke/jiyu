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
- Docker 由来のポートを検知の対象にすること（対象外）
- 機微なヘッダーを伏せずにログへ記録すること（伏せる）
- ログの保存先と、ログの大きさの上限（1 MB）

標準ポートを使えないときの待ち受けポートを変えても、アクセスする URL にポート番号が付くことはない

## いま使える鍵

実装済みの項目は次のとおりである
書かなかった鍵は既定の振る舞いになる

```toml
# URL を初めて割り当てたときにブラウザで開く
open_in_browser = true
# デスクトップ通知を出す
notifications = true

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

# デーモン自身のログの大きさの上限
[logs]
max_size = "1MB"
# プロキシが運んだリクエストをすべてログに書く（既定は失敗したものだけ）
requests = false
# Origin や Referer を差し替えたリクエストをすべてログに書く（既定は変換の種類ごとに一度）
rewrites = false
```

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

jiyu は、上流が返した `Access-Control-Allow-Origin` をブラウザが実際に使っているオリジンへ書き戻し、`Vary: Origin` を足す
`Access-Control-Allow-Credentials` はそのまま通すため、ブラウザ側の CORS は壊れない
`Origin` も `Referer` も持たない要求（curl やサーバー間の通信）と WebSocket の昇格は素通しである

差し替えが働くのは、jiyu 自身が配っている名前のページからの要求に限る
`*.localhost` はどのサイトからでも到達でき、証明書も信頼されているため、外部のページからの要求にまで API が期待するオリジンを名乗ると、その応答を相手に読ませてしまう
どこから来た要求かは、`Origin` があればそれで、なければ `Referer` で判断する
スタイルシートやフォント、画像、通常の遷移は `Referer` しか送らないため、`referer` だけを書いた設定もこれらに効く

データベースやキャッシュなどの既知のサービスと、デバッガのポート（`node --inspect` の 9229、`--inspect-brk` の 9230、worker スレッドの 6499）は、書かなくても対象外である
デバッガのポートは HTTP と WebSocket を話すため応答確認を通ってしまい、`--inspect` を付けて起動した開発サーバーが二つの URL を持つことになるからである

最初から登録してある preset は、`vp run dev`、`cargo run`、`go run`、`python -m http.server`、`uvicorn`、`python -m uvicorn`、`manage.py runserver`、`php artisan serve` である
プロジェクト設定（リポジトリの直下の `jiyu.toml`）にも `dev_commands` を書ける

別の実行系の上で動くコマンドは、実行系とスクリプトのパスを読み飛ばし、スクリプトの名前で比べる
`pnpm dev` が `node /path/to/pnpm.cjs dev` として動くのと同じく、`uvicorn` や `gunicorn`、`flask` などの Python のコマンドは `python /path/to/bin/uvicorn main:app` として動くため、書くのは `uvicorn` や `flask run` でよい
プロジェクトの中のスクリプトは拡張子を含む名前で比べる。Django の `manage.py runserver` はこの形で preset に入っているため、書かなくてよい
`python -m` と `python -c` の後ろはスクリプトではないため読み飛ばさない。`python -m uvicorn` で起動するなら、そのまま `python -m uvicorn` と書く

デーモンは設定ファイルが変わると読み直すため、再起動は要らない
ただし、開発サーバーの登録は、そのあとに起動した開発サーバーから効く
ただし待ち受けポートは起動時に一度だけ使うため、`jiyu daemon stop && jiyu daemon start` で反映する
無視リストは、それ以降に検知した開発サーバーに効き、すでに URL を割り当てた開発サーバーには起動し直したときに効く

鍵の綴りを誤るなどして読めない場合、デーモンは最後に読めた設定を使い続け、`jiyu doctor` が誤りの箇所を示す
