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
- ログの保存先と上限（合計 100 MB、7 日）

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
```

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

最初から登録してある preset は、`vp run dev`、`cargo run`、`go run`、`python -m http.server` である
プロジェクト設定（リポジトリの直下の `jiyu.toml`）にも `dev_commands` を書ける

デーモンは設定ファイルが変わると読み直すため、再起動は要らない
ただし、開発サーバーの登録は、そのあとに起動した開発サーバーから効く
ただし待ち受けポートは起動時に一度だけ使うため、`jiyu daemon stop && jiyu daemon start` で反映する
無視リストは、それ以降に検知した開発サーバーに効き、すでに URL を割り当てた開発サーバーには起動し直したときに効く

鍵の綴りを誤るなどして読めない場合、デーモンは最後に読めた設定を使い続け、`jiyu doctor` が誤りの箇所を示す
