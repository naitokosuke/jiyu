# プロジェクト設定とチームでの利用

ほとんどのプロジェクトは、プロジェクト設定なしで使える
プロジェクト設定が要るのは、モノレポの URL の先頭のラベルを変えたいとき、URL の要らない開発サーバーをチームで外したいとき、[CORS と認証のための機能](cors-and-auth.md)を使うときである

## 置き場所

プロジェクト設定は、リポジトリのルートに `jiyu.toml` または `jiyu.json` として一つだけ置く
Git 管理外のディレクトリでは、そのディレクトリに置く
両方ある場合は `jiyu.toml` だけを使い、`jiyu.json` について警告する

モノレポのパッケージごとの指定も、ルートの設定の中にパッケージのディレクトリ名ごとに書く

## いま書ける項目

- サーバーごとの、URL の先頭のラベルの宣言（`[services]`）
- プロジェクト固有の開発サーバーのコマンドの登録（`dev_commands`）
- プロジェクト固有の検知の無視リスト（`[ignore]`）
- 統一 Origin の値、経路、変換を適用するパス、認証のリダイレクト先のパス（`[unified_origin]`、承認が要る）
- API ごとの、上流へ渡す Origin と Referer の書き換え（`[rewrite]`、承認が要る）
- API ごとの、CORS の許可ヘッダーの付与（`[cors]`、承認が要る）
- 外部 API のインターセプトの対象（`intercept`、承認が要る）
- パスごとの転送先（`[forward]`、承認が要る）

最初の三つは[承認](#承認)を要さない側にあり、残りの五つは承認したときだけ効く
統一 Origin の書き方は[統一 Origin](cors-and-auth.md#統一-origin)にある
書いていない鍵は読まれない

## Origin の書き換えと CORS の許可ヘッダー

自分では変えられない許可リストを持つ API のために、上流へ渡す `Origin` と `Referer` を書き換え、API が CORS に答えない場合は jiyu が許可ヘッダーを付ける（[ADR 0038](../adr/0038-approved-rewrite.md)）
どちらも通信を変えるため、[承認](#承認)したときだけ効く

```toml
[rewrite.api]
origin = "http://localhost:3000"

[rewrite."/api"]
origin = "http://localhost:3000"
referer = "http://localhost:3000/"   # API が Referer も見る場合だけ

[cors]
allow = ["api"]
```

`api` と `/api` は、[`jiyu cors`](cors-and-auth.md#cors-の拒否を診断する) が示すのと同じ API の書き方である
`api` は、画面のページから見た API の名前の先頭のラベルで、`main.shop.localhost` から `api.main.shop.localhost` への要求がこれに当たる
`/api` は、画面のページが自分の名前のそのパスへ送り、開発サーバーか [`[forward]`](#パスごとの転送先) がデプロイ済みの API へ転送する要求である
書いた API への要求だけが変わり、画面の開発サーバー自身への要求は変わらない
`Origin` を `Host` と突き合わせるフレームワーク（Next.js の Server Actions など）が、自分の画面からの要求を拒むことはない

`[rewrite]` が効いた要求の応答では、`Access-Control-Allow-Origin` をブラウザのページの Origin に戻し、`Vary: Origin` を足す
`[cors]` の `allow` に書いた API の応答には、ページの Origin と `Access-Control-Allow-Credentials: true` を付ける
プリフライトには求められたメソッドとヘッダーを許可し、API が `OPTIONS` に `2xx` で答えなければ `200` に変える
どちらも、jiyu が配っている名前のページからの要求にだけ効く

`[rewrite]` はポートを確保しない
`http://localhost:3000` を名乗る統一 Origin のためにポートを確保するのは、グローバル設定の [`[projects.<名前>.rewrite]`](configuration.md#いま使える鍵) である
同じプロジェクトについてグローバル設定にも差し替えがあれば、自分で書いたグローバル設定の方を先に使う

`jiyu cors` で許可 Origin を選ぶと、この `[rewrite.<API>]` の `origin` が書き足される
効いた要求は `jiyu logs` に一度ずつ出る（[状態の確かめ方と直し方](troubleshooting.md)）
デーモンは設定を数秒ごとに読み直すため、承認した設定は開発サーバーを起動し直さなくても数秒で効く

## パスごとの転送先

開発サーバーが `/api` をデプロイ済みの API へ転送していない場合は、jiyu に転送させる（[ADR 0041](../adr/0041-path-forward.md)）
利用者のクッキーを付けた要求を設定の URL へ送るため、[承認](#承認)したときだけ効く

```toml
[forward]
"/api" = "https://dev-api.example.com"
```

この Worktree の名前への、`/api` と `/api/` の下への要求は、開発サーバーではなく `https://dev-api.example.com` へ届く
`/apis` のように接頭辞の文字で始まるだけのパスは、開発サーバーへ届く
複数の接頭辞が当たる場合は、長い方を使う

書いた URL が接頭辞の位置に入り、接頭辞より下のパスとクエリはそのまま続く
`/api/cart?x=1` は `https://dev-api.example.com/cart?x=1` へ送られる
API が `/api` を含むパスを待っている場合は、URL にそれを書く

```toml
[forward]
"/api" = "https://dev-api.example.com/api"
```

Vite の `server.proxy` の `"/api": "https://dev-api.example.com"` は `/api` を残して送るため、同じ API を指すなら後者の書き方になる

`https` の API の証明書は、OS の信頼で確かめる
社内の CA の証明書を持つ API も、この Mac がその CA を信頼していれば届く
確かめられない API には何も送らず、理由を示す 502 を返す
API には、`Host` を API の名前にして送り、`X-Forwarded-For` などの jiyu の転送のヘッダーは付けない

[統一 Origin](cors-and-auth.md#統一-origin) の `paths` と、`[rewrite."/api"]` と `[cors]` の `allow` の `/api` は、開発サーバーが転送する場合と同じく、この転送にも効く
開発サーバーの `server.proxy` から `[forward]` へ移っても、ほかの項目は書き直さずに済む

API が答えた要求は、`jiyu logs` に `from port 5173` の代わりに `from https://dev-api.example.com` と出る（[状態の確かめ方と直し方](troubleshooting.md#何が起きたかを追う)）
デーモンは設定を数秒ごとに読み直すため、承認した設定は開発サーバーを起動し直さなくても数秒で効く

## 検知の無視リスト

無視リストは、[グローバル設定の無視リスト](configuration.md#いま使える鍵)と同じく、ポート、プロセス名、パターンで書く

```toml
[ignore]
ports = [6006]
processes = ["storybook"]
patterns = ["storybook dev"]
```

効くのはこのプロジェクトの開発サーバーだけで、ほかのリポジトリで同じポートやコマンドを使うものは外れない
`vp run dev` が Storybook やモックの API まで一緒に起動する場合に、チームの全員が自分のグローバル設定に書き写さずに済む
当たったものは `jiyu ls --all` に `` ignored by the project config (pattern `storybook dev`) `` のように出る
承認が要らないのは、できることがこのプロジェクトの開発サーバーから URL を外すことだけで、通信を書き換えないからである（[ADR 0028](../adr/0028-ignore-patterns.md)）

ほかのプロジェクト設定と同じく、開発サーバーを検知したときに読むため、書き換えたあとは開発サーバーを起動し直すと効く

## インターセプトの対象

ブラウザがデプロイ済みの API のドメインを直接呼ぶ構成では、そのドメインを `intercept` に並べる

```toml
intercept = ["api.dev.example.com"]
```

並べたドメインへの通信は、[`jiyu browser`](cors-and-auth.md#外部-api-のインターセプト) で起動した専用のブラウザの中でだけ jiyu を通る
承認してから数秒のうちに効く
`[unified_origin]` の `route = "domain"` と、`[rewrite."<ドメイン>"]` は、ここに並べたドメインへの要求に効く

## グローバル設定と読まない鍵

上流へ渡す `Origin` と `Referer` の差し替えは、[グローバル設定](configuration.md#いま使える鍵)の側にも `[projects.<名前>.rewrite]` として実装してある
自分の設定ファイルに自分で書く値であり、承認の対象にならないためである

読まない鍵が書かれていても、その鍵だけを読み飛ばし、ファイルのほかの設定はそのまま効く
グローバル設定と違って読み飛ばした鍵を `jiyu doctor` に挙げないのは、プロジェクト設定が clone とともに手元に入るものであり、この jiyu より新しい jiyu のための設定である場合があるからである

## 承認

プロジェクト設定はリポジトリに含まれるため、clone しただけのリポジトリの設定を jiyu は無条件には信用しない
通信を書き換える機能（上の一覧で承認が要るとした項目）は、利用者が内容を確かめて承認したプロジェクトでだけ有効になる

```sh
jiyu setup
```

`jiyu setup` は設定の内容を示し、承認を求める
`y` と答えたときだけ承認し、Enter だけでは承認しない
承認の記録は手元に保存し、リポジトリには書き込まない
`jiyu uninstall` は、ほかのファイルとあわせて承認の記録も取り除く

承認できるのは端末の前の利用者だけである
エージェントやスクリプトが `jiyu setup` を実行しても、内容を示すだけで承認しない（[ADR 0031](../adr/0031-approval-record.md)）

いまプロジェクト設定から読む項目のうち、承認が要るのは `[unified_origin]`、`[rewrite]`、`[cors]`、`intercept`、`[forward]` である（[ADR 0016](../adr/0016-project-approval.md)、[ADR 0038](../adr/0038-approved-rewrite.md)、[ADR 0039](../adr/0039-chromium-profile-for-interception.md)、[ADR 0041](../adr/0041-path-forward.md)）
`[rewrite]`、`[cors]`、`intercept`、`[forward]` は、承認したあとで内容が変わると数秒のうちに効かなくなり、承認し直せば数秒のうちにまた効く

承認がなくても、URL の割り当てや SSR 用の環境変数など、他人の書いた設定に左右されない機能は動く
承認が要る項目を書いた未承認のプロジェクトで開発サーバーが動いている場合は、承認すれば有効になる機能があることが `jiyu ls` に表示される
承認が要る項目を書いていないプロジェクトと、プロジェクト設定を持たないプロジェクトには、承認を求めない

同じリポジトリの Worktree は、設定の内容が承認したものと同じであれば承認済みとして扱う
Worktree を増やすたびに `jiyu setup` を実行する必要はない
同じリポジトリを別に clone した場合は、別に手に入れた設定として改めて承認を求める

## 設定が変わったとき

承認したあとで設定の内容が変わると（pull で取り込んだ場合や、自分で編集した場合）、承認が要る機能は止まり、再承認が必要であることが `jiyu ls` に表示される
内容を確かめて、もう一度 `jiyu setup` を実行する
比べるのはファイルの中身そのものなので、コメントや空白だけを変えた場合も承認し直しになる

`jiyu cors` で許可 Origin を保存した場合のように、jiyu の操作を通じて設定が変わったときは、再承認は要らない
ただし、保存する前の内容が承認済みでなかった場合は、保存したあとも承認済みにならない
保存する前に設定ファイルがなかった場合は、`jiyu cors` が作った内容を示し、承認済みとして記録する

## チームで使う

プロジェクト設定をリポジトリに含めても、jiyu を使わないメンバーの開発には影響しない
jiyu を使うメンバーは、clone したあと `jiyu setup` で一度承認すれば、同じ設定で使える

`[services]`、`dev_commands`、`[ignore]` は承認を要さない側にあるため、clone しただけで効く
`[unified_origin]`、`[rewrite]`、`[cors]`、`intercept`、`[forward]` は、メンバーそれぞれが承認したときに効く
