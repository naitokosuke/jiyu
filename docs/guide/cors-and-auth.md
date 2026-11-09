# 変えられない CORS 許可リストと認証のリダイレクト先

jiyu は Worktree ごとに別の URL を割り当てるため、Worktree ごとに Origin も分かれる
クッキーやローカルストレージが Worktree の間で混ざらない代わりに、次の二つが起きうる

- デプロイ済みの dev API が `http://localhost:3000` のような特定の Origin だけを許可していると、どの Worktree からも CORS で拒否される
- 認証サービスに登録したリダイレクト先が `http://localhost:3000/callback` に固定されていると、ログインの応答が Worktree に戻らない

許可リストやリダイレクト先を自分で変えられるなら、Worktree の URL を追加するのが本番に近い解決である
変えられない場合のために、jiyu は以下の機能を持つ
いずれも本番と異なる振る舞いを生むため、明示的に設定したときだけ働く

これらは拡張機能であり、コア機能を先に完成させる方針のもとで後回しにしてある（[機能の段階](../requirements.md#機能の段階)）
いま動くのは次節の二つ、[API への転送](#api-への転送を-jiyu-に任せる)、[統一 Origin](#統一-origin)、予約ポートを示して取り戻す [`jiyu port`](commands.md#診断と修復)、[CORS の拒否の診断](#cors-の拒否を診断する)、[外部 API のインターセプト](#外部-api-のインターセプト)である

## いま使えるもの

上の機能のうち、**上流へ渡す `Origin` の差し替え**と、その**ポートの確保**、プロジェクト設定による API ごとの書き換えと許可ヘッダーの付与が実装済みである
差し替えとポートの確保は、自分の設定ファイル（`~/.config/jiyu/config.toml`）にプロジェクトごとに書く

```toml
[projects.shop.rewrite]
origin = "http://localhost:3000"
```

この一行で二つのことが起きる

- 上流へのリクエストの `Origin` が `http://localhost:3000` に差し替わる
- jiyu が稼働中つねにポート 3000 を確保し、どの開発サーバーにも使わせない（[予約ポート](#予約ポート)）

`origin` がデプロイ済みの API のドメインを名乗る場合と、ポートを持たない場合は、確保するものがないため差し替えだけが働く

自分で書いた設定なので承認は要らない
チームで共有するなら、リポジトリの `jiyu.toml` に[統一 Origin](#統一-origin)として書く

統一 Origin のポートを要らない場合は、プロジェクト設定に API ごとに書き、`jiyu setup` で承認する（[Origin の書き換えと CORS の許可ヘッダー](project-config.md#origin-の書き換えと-cors-の許可ヘッダー)）

```toml
[rewrite.api]
origin = "http://localhost:3000"

[cors]
allow = ["api"]
```

`[rewrite.api]` は、画面のページから `api.main.shop.localhost` のような API の名前への要求にだけ効き、画面の開発サーバー自身への要求は変えない
`[cors]` の `allow` は、CORS に答えない API の代わりに、jiyu が画面のページを許可するヘッダーを付ける
プロジェクト設定の `[rewrite]` はポートを確保しない
同じプロジェクトについて自分の設定ファイルにも差し替えがあれば、そちらを先に使う
統一 Origin の変換が効く要求には、こちらは効かない

差し替えが効いたリクエストは、`[logs]` の `rewrites = true` でログに残せる
ブラウザが送った値と上流へ渡した値が並ぶため、期待と違う要求が変わっていないかを `jiyu logs` で確かめられる（[状態の確かめ方と直し方](troubleshooting.md)）

効くのは jiyu を通る通信のうち、jiyu 自身が配っている名前のページからの要求だけである
開発サーバーが `/api` を API へ転送している構成はこれで通る
開発サーバーが転送しない場合は、次節の `[forward]` で jiyu に転送させれば、同じ書き換えと許可ヘッダーが効く
ブラウザがデプロイ済みの API のドメインを絶対 URL で直接呼ぶ構成は、ふだんのブラウザでは jiyu を通らない
その構成では、API のドメインを[インターセプトの対象](#外部-api-のインターセプト)に書き、`jiyu browser` で開いたブラウザで開発すると、同じ差し替えが効く

## API への転送を jiyu に任せる

上の書き換えも、次の[統一 Origin](#統一-origin) の `path` の経路も、画面のページが自分の名前の `/api` を呼び、それが API へ届くことを前提にしている
開発サーバーに Vite の `server.proxy` のような転送の設定がない場合は、プロジェクト設定の `[forward]` で jiyu に転送させる（[パスごとの転送先](project-config.md#パスごとの転送先)）

```toml
[forward]
"/api" = "https://dev-api.example.com"

[unified_origin]
origin = "http://localhost:3000"
paths = ["/api"]
```

`/api/cart` への要求は `https://dev-api.example.com/cart` へ届き、そのとき統一 Origin の変換が、開発サーバーが転送する場合と同じく効く
`[rewrite."/api"]` と、`[cors]` の `allow` の `/api` も同じである
API の証明書は OS の信頼で確かめ、確かめられない API には何も送らない
承認が要り、承認するまでは `/api` もほかのパスと同じく開発サーバーへ届く

jiyu が外のサーバーへ要求を送るのは、承認したこの設定が挙げた URL へ、ブラウザがそのパスへ送った要求を渡すときだけである（[外部との通信](../requirements.md#外部との通信)）

## CORS の拒否を診断する

CORS による拒否が疑われると、jiyu は同じプロジェクトと同じ API の組につき一度だけ通知を出す
通知をクリックすると `jiyu cors` がクリップボードに入る

```sh
jiyu cors
```

`jiyu cors` は、拒否の理由の推定と、API 側が許可している Origin を示す（[jiyu cors](commands.md#jiyu-cors)）
診断はプロキシを通ったリクエストからの推定であり、ブラウザの最終判定そのものではない（[ADR 0037](../adr/0037-cors-diagnosis.md)）

jiyu から見えるのは、次の三つの構成である

- 画面の開発サーバーが、jiyu の別の名前の API サーバーを呼ぶ構成（モノレポで `web` と `api` を同時に起動する場合など）
  ブラウザが判定に使う `Access-Control-Allow-Origin` などを、ブラウザと同じ順に読む
- 画面の開発サーバーか `[forward]` が `/api` などを、デプロイ済みの API へ転送する構成
  ブラウザはこの要求を CORS で判定しないが、API がブラウザの付けた `Origin` を見て断ることがある
  API が断った応答で、許可する Origin を名乗っている場合に限り、拒否と推定する
- ブラウザがデプロイ済みの API のドメインを直接呼び、そのドメインを [`jiyu browser` のブラウザでインターセプトしている](#外部-api-のインターセプト)構成
  一つ目と同じく、ブラウザと同じ順に応答のヘッダーを読む
  API はドメインの名前そのもので表し、`api.dev.example.com` であれば、どの Worktree から呼んでも同じ組になる

ブラウザがデプロイ済みの API のドメインを直接呼ぶ構成でも、インターセプトしていない要求は jiyu を通らないため、診断されない

同じ API は Worktree が変わっても同じ組として扱う
`api.main.shop.localhost` と `api.fix-cart.shop.localhost` はどちらもプロジェクト `shop` の API `api` であり、通知は合わせて一度である
一度通知した組は、デーモンを再起動しても通知し直さない
通知を止めたいときは、ほかの通知と同じく `notifications = false` にする（[設定ファイル](configuration.md#いま使える鍵)）

端末で `jiyu cors` を実行すると、診断が示した許可 Origin の候補から一つを選べる
選んだ Origin は、拒否を受けた開発サーバーの Worktree のプロジェクト設定に、`[rewrite.<API>]` の `origin` として書き足される
インターセプトしたドメインへの要求は開発サーバーを通らないため、要求を送った画面の Worktree の設定に書き足す

```text
Save an origin for jiyu to show the API in place of the page's, in the project config:
  1. http://localhost:3000  for https://api.main.shop.localhost
Which? [1-1, Enter for none] 1
✓ Saved: requests from the pages jiyu serves to https://api.main.shop.localhost show the API http://localhost:3000, in /src/shop/jiyu.toml.
It takes effect within a few seconds.
```

この保存は利用者自身の操作であるため、承認済みの設定に書き足した場合は再承認は要らない
承認していない設定に書き足した場合は承認済みにならず、`jiyu setup` が要る
設定ファイルがなかった場合は `jiyu.toml` を作り、その内容を示して承認済みとして記録する
エージェントやスクリプトから実行した場合は、診断を示すだけで何も保存しない

API が許可する Origin を名乗らない拒否には、選べる候補がない
CORS に答えない API であれば、`jiyu cors` が示すとおり、プロジェクト設定の `[cors]` の `allow` にその API を書いて承認する
`[cors]` はインターセプトしたドメインへの応答には効かないため、`jiyu cors` もそのときは示さない

## 統一 Origin

API の許可リストやリダイレクト先に固定されている `http://localhost:<port>` を、jiyu では統一 Origin と呼ぶ
プロジェクト設定で統一 Origin を宣言すると、すべての Worktree からのアクセスが統一 Origin からのものとして API に届き、応答は各 Worktree のブラウザが受理できる形に戻る
複数の Worktree が同時に同じ API を使っても、それぞれが自分の画面で動く

プロジェクト設定（リポジトリの `jiyu.toml`）に、統一 Origin の値、経路、変換を適用するパス、認証のリダイレクト先のパスを書く

```toml
[unified_origin]
origin = "http://localhost:3000"
route = "path"
paths = ["/api"]
callbacks = ["/callback"]
```

`callbacks` は[認証のリダイレクト](#認証のリダイレクト)で使う

経路（`route`）は次の二つから選ぶ

- `path`：同じ Origin のパス（`/api` など）を API へ転送する経路で、既定である
  開発サーバーのプロキシ設定（Vite の `server.proxy` など）か、[`[forward]`](#api-への転送を-jiyu-に任せる) が `/api` を API へ転送する構成がこれに当たる
- `domain`：ブラウザが API のドメインを直接使う経路
  この経路はブラウザの通信を途中で受け取る必要があるため、`jiyu browser` で起動した専用のブラウザの中でだけ働く
  API のドメインを [`intercept`](#外部-api-のインターセプト) にも書く
  クッキーは API のドメインのまま完結するため、`Set-Cookie` は変えない

`path` の経路で変換するのは、`paths` に挙げたパスとその下への要求だけである
`/api` は `/api/cart` を含み、`/apis` を含まない
アプリ自身のページや HMR は変換しない
Next.js の Server Actions のように Origin を自分の名前と突き合わせる仕組みが、統一 Origin を名乗った要求を拒むためである（[ADR 0035](../adr/0035-unified-origin-conversion.md)）

変換は次のとおりである

- API へのリクエストの `Origin` を統一 Origin にする
  ブラウザは同じ Origin への GET に `Origin` を付けないため、付いていなければ付ける
- `Referer` は、パスとクエリを保ったまま前を統一 Origin に置き換える
  ブラウザが送らなかった `Referer` は付けない
- 応答の `Access-Control-Allow-Origin` を、ブラウザが送った Origin に書き戻し、`Vary: Origin` を付ける
  ブラウザの HTTP キャッシュが、ほかの Worktree 向けの応答を使い回さないためである
- 応答の `Set-Cookie` から `Domain` を外し、`SameSite=None` に `Secure` がなければ足す
  クッキーは Worktree の名前だけのものになり、Worktree の間で混ざらない
- プリフライト（`OPTIONS`）にも同じ変換を適用する

変換は要求ごとに、その要求をブラウザが送った Worktree について行うため、複数の Worktree が同時に同じ API を使っても混ざらない
別のサイトのページからの要求は変換しない

この設定は承認が要る（[承認](project-config.md#承認)）
未承認のあいだは何も変換せず、`jiyu ls` が `jiyu setup` を促す
承認した後で設定を書き換えると、数秒のうちに変換が止まる

変換を適用したリクエストは、変換の前後とともに `jiyu logs` で確かめられる
既定では形ごとに最初の一件だけを書き、`[logs]` の `rewrites = true` ですべてを書く

## 予約ポート

統一 Origin を宣言すると、jiyu はそのポート番号を稼働中つねに確保し、どの開発サーバーにも使わせない
開発サーバーがそのポートを取って jiyu を迂回することを防ぐためである
Vite のように使用中のポートを避けて次の空きポートへ移る開発サーバーは、そのまま別のポートで起動し、jiyu が URL を割り当てる

確保は IPv4 と IPv6 のループバックの双方に対して行い、片方しか取れなければどちらも取らない
片方だけを握ると、残りの一方を開発サーバーが取り、どちらが応答するかがブラウザの名前解決に委ねられるからである

プロジェクト設定の統一 Origin は、承認した時点で確保する
自分の設定ファイルの `[projects.<名前>.rewrite]` の確保はデーモンの起動時に一度だけ行うため、足したときは待ち受けポートと同じく `jiyu daemon stop && jiyu daemon start` で反映する
一度確保したポートは、設定を書き換えてもデーモンが止まるまで確保し続ける

予約ポートをブラウザで開くと、各 Worktree の URL を案内するページが表示される
認証サービスから戻ってきた応答だけは例外で、次の[認証のリダイレクト](#認証のリダイレクト)に従う

予約と併用できない設定には次のものがあり、`jiyu ls --all` と `jiyu doctor` に原因と直し方が表示される

- 使用中のポートでも移らずに失敗する設定（Vite の `server.strictPort` など）
- すべてのネットワークインターフェースで待ち受ける設定（Vite の `server.host` や `--host` など）
  この設定の開発サーバーは `SO_REUSEADDR` によって予約と同居して bind に成功してしまうが、ループバック宛の接続は jiyu が受け取るため、その開発サーバーには URL を割り当てない（[ADR 0008](../adr/0008-unified-origin.md)）

予約ポートをすでにほかのプロセスが使っている場合は、その PID とプロセス名が `jiyu ls`、`jiyu doctor`、`jiyu port` に示される
すべてのネットワークインターフェースで待ち受けるプロセスの横では、macOS はループバックへの確保を許すが、jiyu はそれもしない
確保すれば、そのプロセスに届いていたループバック宛の接続が、どちらの側にもエラーを出さずに jiyu へ届くようになるからである

稼働中の開発サーバーから予約を取り上げることになるため、jiyu は `jiyu port --take <port>` で指示されるまで取り上げない
`jiyu port --take` は使っているプロセスを示して止めてよいかを尋ね、止めると答えたときだけ終了を求めてポートを確保する（[jiyu port](commands.md#診断と修復)）
示される使用元は表示したときのものである
デーモンの起動時に使われていたポートは、そのプロセスが終わると空いていると示されるが、自動では確保しないため、そのときも `jiyu port --take` を打つ

複数のプロジェクトが同じポートを宣言した場合は、一つだけが確保でき、残りは `jiyu ls` と `jiyu doctor` にどのプロジェクトが持っているかとともに表示される
自分の設定ファイルの宣言が先で、その中では名前が先に来るプロジェクトが確保する
プロジェクト設定の宣言はその後で、先に承認されたプロジェクトが確保する
同じリポジトリの Worktree どうしは、同じポートを宣言しても一つのプロジェクトとして確保を分け合う

## 認証のリダイレクト

認証サービスから統一 Origin へ戻ってきた応答は、ログインを始めた Worktree の URL へ、パスとクエリを保ったまま届く
届け先を一つに決められない場合（複数の Worktree でほぼ同時にログインを始めた場合など）は、候補の Worktree を並べたページが表示され、届け先を選ぶ
承認した[統一 Origin](#統一-origin)を宣言したプロジェクトで働く

届け先は次のように決まる（[ADR 0020](../adr/0020-auth-redirect-routing.md)）

- 開発サーバーが認証サービスへ転送したとき、その転送の `redirect_uri` が統一 Origin であれば、jiyu はそこにある `state` とログインを始めた Worktree の URL を覚える
  戻ってきた応答の `state` が覚えたものと一致すれば、その Worktree へ届ける
  覚えた `state` は、一度使うか 10 分経つと忘れる
- `state` が一致しない応答のうち、`callbacks` に挙げたパス（とその下）へのものは、直近 10 分以内に画面を開いた Worktree が一つだけならその Worktree へ届ける
  ブラウザ上のスクリプトが認証サービスへ直接遷移する構成（SPA が PKCE で認可要求を組み立てる場合など）は、jiyu が `state` を見られないため、こちらで届く
- それ以外の場合は、統一 Origin の Worktree を並べたページで届け先を選ぶ
  直近に画面を開いた Worktree が複数あればそれらを、一つもなければ稼働中のすべてを並べる
- `state` が一致せず、`callbacks` の下でもない要求には、ふだんどおり Worktree を案内するページを返す

届けるときは 302 で転送する
認可コードや `state` はアプリの開発サーバーがそのまま検証し、ログインの開始時に Worktree の名前に保存されたクッキーもそのまま使われる
`jiyu logs` に残るのは届け先の名前だけで、クエリは書かない

ログインの状態は Worktree ごとに分かれるため、Worktree を増やすとその Worktree でもう一度ログインすることになる

## 外部 API のインターセプト

ブラウザが外部 API のドメインを直接使う構成で Origin を変換するには、jiyu がそのドメインの通信を受け取る必要がある
jiyu はこれを、`jiyu browser` で起動する専用のブラウザの中だけで行う

対象のドメインは、プロジェクト設定に並べる（[インターセプトの対象](project-config.md#インターセプトの対象)）

```toml
intercept = ["api.dev.example.com"]
```

他人が書いた設定で通信を傍受させないため、この項目は承認したプロジェクトでだけ効く
`jiyu setup` で承認してから、専用のブラウザを開く

```sh
jiyu setup
jiyu browser
```

URL を省くと、いまの Worktree の URL を開く
`jiyu browser https://main.shop.localhost` のように URL を渡すこともできる

専用のブラウザは Chrome、Chromium、Edge、Brave のうち最初に見つかったもので、ふだんのプロファイルとは別のプロファイルで起動する
インターセプト用の証明書はこのブラウザにだけ起動時の引数で信頼させ、OS とふだんのブラウザには一切加えない（[ADR 0039](../adr/0039-chromium-profile-for-interception.md)）
Safari と Firefox は、そのブラウザだけに証明書を信頼させる手立てがないため使えない
このブラウザは起動時の引数について上部に警告を出すが、専用のブラウザであることの目印でもある

対象のドメインへの通信は、jiyu が受け取って本来のドメインへ送る
ページが jiyu の名前のもので、そのプロジェクトが `route = "domain"` の[統一 Origin](#統一-origin)か [`Origin` の差し替え](#いま使えるもの)を書いていれば、ここでもその変換が効き、応答はページが受理できる形に戻る
クッキーは本来のドメインのまま完結する
対象でない通信は、中身を見ずにそのまま通す

承認や設定の変更は、ブラウザを開き直さなくても数秒のうちに効く
インターセプトを始めたドメインは、ドメインごとに一度 `jiyu logs` に残る
デーモンが止まっている間は、専用のブラウザで HTTPS のサイトを開けない
デーモンが待ち受けるポートをほかのプロセスが使っている間は、インターセプトが働かず、`jiyu doctor` がその使用元を示す（[専用のブラウザが使えない](troubleshooting.md#専用のブラウザが使えない)）
プロファイルはデータディレクトリにあり、`jiyu uninstall` がほかのファイルとあわせて取り除く

## 本番との違い

統一 Origin を使っている間は、API は本番と異なる Origin からのリクエストを受け取る
Origin に依存する API 側の振る舞い（CSRF 対策など）の違いは、開発中は見えなくなる
