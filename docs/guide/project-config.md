# プロジェクト設定とチームでの利用

ほとんどのプロジェクトは、プロジェクト設定なしで使うことができます。
プロジェクト設定が必要になるのは、次のような場合です。

* モノレポの URL の先頭のラベルを変えたいとき
* URL の要らない開発サーバーを、チームで外したいとき
* [CORS と認証のための機能](cors-and-auth.md)を使うとき

## 置き場所

プロジェクト設定は、リポジトリのルートに `jiyu.toml` または `jiyu.json` として一つだけ置きます。
Git 管理外のディレクトリでは、そのディレクトリに置きます。
ただし、Git 管理外のディレクトリで読むのは、承認が要る項目だけです。
`[services]`、`dev_commands`、`[ignore]` は読みません。
両方ある場合は `jiyu.toml` だけを使います。
グローバル設定と違って、`jiyu.json` について警告はしません。

モノレポのパッケージごとの指定も、ルートの設定の中に記述します。
`[services]` には、URL の先頭のラベルごとに、そのサーバーのポートを記述します。

## いま書ける項目

プロジェクト設定には、次の項目を記述できます。

* サーバーごとの、URL の先頭のラベルの宣言 (`[services]`)
* プロジェクト固有の開発サーバーのコマンドの登録 (`dev_commands`)
* プロジェクト固有の検知の無視リスト (`[ignore]`)
* 統一 Origin の値、経路、変換を適用するパス、認証のリダイレクト先のパス (`[unified_origin]`、承認が要る)
* API ごとの、上流へ渡す Origin と Referer の書き換え (`[rewrite]`、承認が要る)
* API ごとの、CORS の許可ヘッダーの付与 (`[cors]`、承認が要る)
* 外部 API のインターセプトの対象 (`intercept`、承認が要る)
* パスごとの転送先 (`[forward]`、承認が要る)

最初の三つは、[承認](#承認)なしで効きます。
残りの五つは、承認したときだけ効きます。
統一 Origin の書き方は、[統一 Origin](cors-and-auth.md#統一-origin)で説明しています。
ここに挙げていない鍵は読まれません。

## Origin の書き換えと CORS の許可ヘッダー

自分では変えられない許可リストを持つ API のために、jiyu は上流へ渡す `Origin` と `Referer` を書き換えることができます。
API が CORS に答えない場合は、jiyu が許可ヘッダーを付けることもできます ([ADR 0038](../adr/0038-approved-rewrite.md))。
どちらも通信を変えるため、[承認](#承認)したときだけ効きます。

```toml
[rewrite.api]
origin = "http://localhost:3000"

[rewrite."/api"]
origin = "http://localhost:3000"
referer = "http://localhost:3000/"   # API が Referer も見る場合だけ

[cors]
allow = ["api"]
```

`api` と `/api` は、[`jiyu cors`](cors-and-auth.md#cors-の拒否を診断する) が示すのと同じ API の書き方です。
`api` は、画面のページから見た API の名前の先頭のラベルです。
`main.shop.localhost` から `api.main.shop.localhost` への要求が、これに当たります。
`/api` は、画面のページが自分の名前のそのパスへ送る要求です。
この要求は、開発サーバーか [`[forward]`](#パスごとの転送先) がデプロイ済みの API へ転送します。

記述した API への要求だけが変わり、画面の開発サーバー自身への要求は変わりません。
そのため、`Origin` を `Host` と突き合わせるフレームワーク (Next.js の Server Actions など) が、自分の画面からの要求を拒むことはありません。

`[rewrite]` が効いた要求の応答では、`Access-Control-Allow-Origin` をブラウザのページの Origin に戻し、`Vary: Origin` を足します。
`[cors]` の `allow` に記述した API の応答には、ページの Origin と `Access-Control-Allow-Credentials: true` を付けます。
プリフライトには、求められたメソッドとヘッダーを許可します。
API が `OPTIONS` に `2xx` で答えなければ、`200` に変えます。
どちらも、jiyu が配っている名前のページからの要求にだけ効きます。

`[rewrite]` はポートを確保しません。
`http://localhost:3000` のようなポートを確保するのは、承認した `[unified_origin]` の `origin` と、グローバル設定の [`[projects.<名前>.rewrite]`](configuration.md#いま使える鍵) です。
同じプロジェクトについてグローバル設定にも差し替えがあれば、自分で記述したグローバル設定の方を先に使います。

`jiyu cors` で許可 Origin を選ぶと、この `[rewrite.<API>]` の `origin` が書き足されます。
効いた要求は、`jiyu logs` に一度ずつ出ます ([状態の確かめ方と直し方](troubleshooting.md))。
デーモンは設定を数秒ごとに読み直すため、承認した設定は開発サーバーを起動し直さなくても数秒で効きます。

## パスごとの転送先

開発サーバーが `/api` をデプロイ済みの API へ転送していない場合は、jiyu に転送させることができます ([ADR 0041](../adr/0041-path-forward.md))。
利用者のクッキーを付けた要求を設定の URL へ送るため、この設定も[承認](#承認)したときだけ効きます。

```toml
[forward]
"/api" = "https://dev-api.example.com"
```

この Worktree の名前への要求のうち、`/api` と `/api/` の下への要求は、開発サーバーではなく `https://dev-api.example.com` へ届きます。
`/apis` のように、接頭辞の文字で始まるだけのパスは開発サーバーへ届きます。
複数の接頭辞が当たる場合は、長い方を使います。

記述した URL が接頭辞の位置に入り、接頭辞より下のパスとクエリはそのまま続きます。
たとえば、`/api/cart?x=1` は `https://dev-api.example.com/cart?x=1` へ送られます。
API が `/api` を含むパスを待っている場合は、URL にそれを記述してください。

```toml
[forward]
"/api" = "https://dev-api.example.com/api"
```

Vite の `server.proxy` の `"/api": "https://dev-api.example.com"` は、`/api` を残して送ります。
そのため、同じ API を指すなら後者の書き方になります。

`https` の API の証明書は、OS の信頼で検証します。
社内の CA の証明書を持つ API も、この Mac がその CA を信頼していれば届きます。
検証できない API には何も送らず、理由を示す 502 を返します。
API には、`Host` を API の名前にして送り、`X-Forwarded-For` などの jiyu の転送のヘッダーは付けません。

[統一 Origin](cors-and-auth.md#統一-origin) の `paths` は、開発サーバーが転送する場合と同じく、この転送にも効きます。
`[rewrite."/api"]` と、`[cors]` の `allow` の `/api` も同じです。
そのため、開発サーバーの `server.proxy` から `[forward]` へ移っても、ほかの項目は書き直さずに済みます。

API が答えた要求は、失敗したときと `[logs]` の `requests = true` のときにログに書き、`jiyu logs` に `from port 5173` の代わりに `from https://dev-api.example.com` と出ます ([状態の確かめ方と直し方](troubleshooting.md#何が起きたかを追う))。
デーモンは設定を数秒ごとに読み直すため、承認した設定は開発サーバーを起動し直さなくても数秒で効きます。

## 検知の無視リスト

無視リストは、[グローバル設定の無視リスト](configuration.md#いま使える鍵)と同じく、ポート、プロセス名、パターンで記述します。

```toml
[ignore]
ports = [6006]
processes = ["storybook"]
patterns = ["storybook dev"]
```

効くのはこのプロジェクトの開発サーバーだけです。
ほかのリポジトリで同じポートやコマンドを使うものは外れません。
`vp run dev` が Storybook やモックの API まで一緒に起動する場合に、チームの全員が自分のグローバル設定に書き写さずに済みます。
当たったものは、`jiyu ls --all` に `` ignored by the project config (pattern `storybook dev`) `` のように出ます。

無視リストに承認が要らないのは、できることがこのプロジェクトの開発サーバーから URL を外すことだけだからです。
通信を書き換えることはありません ([ADR 0028](../adr/0028-ignore-patterns.md))。

ほかのプロジェクト設定と同じく、無視リストは開発サーバーを検知したときに読みます。
そのため、書き換えたあとは開発サーバーを起動し直してください。

## インターセプトの対象

ブラウザがデプロイ済みの API のドメインを直接呼ぶ構成では、そのドメインを `intercept` に並べます。

```toml
intercept = ["api.dev.example.com"]
```

並べたドメインへの通信は、[`jiyu browser`](cors-and-auth.md#外部-api-のインターセプト) で起動した専用のブラウザの中でだけ jiyu を通ります。
この設定は、承認してから数秒のうちに効きます。
`[unified_origin]` の `route = "domain"` と `[rewrite."<ドメイン>"]` は、ここに並べたドメインへの要求に効きます。

## グローバル設定と読まない鍵

上流へ渡す `Origin` と `Referer` の差し替えは、[グローバル設定](configuration.md#いま使える鍵)の側にも `[projects.<名前>.rewrite]` として実装してあります。
自分の設定ファイルに自分で記述する値であり、承認の対象にならないためです。

読まない鍵が記述されていても、その鍵だけを読み飛ばし、ファイルのほかの設定はそのまま効きます。
グローバル設定と違って、読み飛ばした鍵を `jiyu doctor` に挙げることはしません。
プロジェクト設定は clone とともに手元に入るものであり、この jiyu より新しい jiyu のための設定である場合があるからです。

## 承認

プロジェクト設定はリポジトリに含まれるため、jiyu は clone しただけのリポジトリの設定を無条件には信用しません。
通信を書き換える機能 (上の一覧で承認が要るとした項目) は、利用者が内容を確認して承認したプロジェクトでだけ有効になります。
承認するには、次のコマンドを実行します。

```sh
jiyu setup
```

`jiyu setup` は、設定の内容を示して承認を求めます。
`y` か `yes` と答えたときだけ承認し、Enter だけでは承認しません。
承認の記録は手元に保存し、リポジトリには書き込みません。
`jiyu uninstall` は、ほかのファイルとあわせて承認の記録も取り除きます。

承認できるのは、端末の前の利用者だけです。
エージェントやスクリプトが `jiyu setup` を実行しても、内容を示すだけで承認しません ([ADR 0031](../adr/0031-approval-record.md))。

現在プロジェクト設定から読む項目のうち、承認が要るのは `[unified_origin]`、`[rewrite]`、`[cors]`、`intercept`、`[forward]` です ([ADR 0016](../adr/0016-project-approval.md)、[ADR 0038](../adr/0038-approved-rewrite.md)、[ADR 0039](../adr/0039-chromium-profile-for-interception.md)、[ADR 0041](../adr/0041-path-forward.md))。
`[rewrite]`、`[cors]`、`intercept`、`[forward]` は、承認したあとで内容が変わると、数秒のうちに効かなくなります。
承認し直せば、数秒のうちにまた効きます。

承認が無くても、URL の割り当てや SSR 用の環境変数など、他人の書いた設定に左右されない機能は動きます。
承認が要る項目を記述した未承認のプロジェクトで開発サーバーが動いている場合は、承認すれば有効になる機能があることが `jiyu ls` に表示されます。
承認が要る項目を記述していない未承認のプロジェクトについては、`jiyu ls` に何も表示しません。
プロジェクト設定を持たないプロジェクトでは、`jiyu setup` も承認するものが無いことを示して終わります。

同じリポジトリの Worktree は、設定の内容が承認したものと同じであれば承認済みとして扱います。
そのため、Worktree を増やすたびに `jiyu setup` を実行する必要はありません。
同じリポジトリを別に clone した場合は、別に手に入れた設定として、改めて承認を求めます。

## 設定が変わったとき

承認したあとで設定の内容が変わると、承認が要る機能は止まります。
pull で取り込んだ場合も、自分で編集した場合も同じです。
このとき、再承認が必要であることが `jiyu ls` に表示されます。
内容を確認して、もう一度 `jiyu setup` を実行してください。
比べるのはファイルの中身そのものなので、コメントや空白だけを変えた場合も承認し直しになります。

`jiyu cors` で許可 Origin を保存した場合のように、jiyu の操作を通じて設定が変わったときは、再承認は必要ありません。
ただし、保存する前の内容が承認済みでなかった場合は、保存したあとも承認済みになりません。
保存する前に設定ファイルが無かった場合は、`jiyu cors` が作った内容を示し、承認済みとして記録します。

## チームで使う

プロジェクト設定をリポジトリに含めても、jiyu を使わないメンバーの開発には影響しません。
jiyu を使うメンバーは、clone したあと `jiyu setup` で一度承認すれば、同じ設定で使うことができます。

`[services]`、`dev_commands`、`[ignore]` は承認を必要としないため、clone しただけで効きます。
`[unified_origin]`、`[rewrite]`、`[cors]`、`intercept`、`[forward]` は、メンバーそれぞれが承認したときに効きます。
