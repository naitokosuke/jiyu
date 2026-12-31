# 統一 Origin の変換を、承認済みのプロジェクト設定が挙げたパスへの要求に限って行う

## 状態

採用 ([ADR 0008](0008-unified-origin.md) を補う)。

## 文脈

ADR 0008 は、上流へのリクエストの Origin を統一 Origin に揃えると決めました。
応答の `Access-Control-Allow-Origin` はブラウザの Origin へ書き戻し、`Vary: Origin` を付けるとしています。
同一 Origin のパスを API へ転送する経路では、`Set-Cookie` の Domain 属性と `SameSite` の調整が要ることも挙げました。
一方で、次のことは決めていませんでした。

* どの要求に変換を適用するか。
* jiyu が配っているページからの要求かを、Origin も Referer もない要求についてどう見分けるか。
* `Set-Cookie` をどう調整するか。
* 承認済みのプロジェクト設定をいつ読み、承認後の書き換えにいつ気付くか。
* 予約ポートを宣言するプロジェクトが複数あるとき、どの順で先とするか。

## 決定

プロジェクト設定の `[unified_origin]` には、次の三つを記述します。
統一 Origin の値 (`origin`)、経路 (`route`)、同一 Origin の経路で API へ通じるパス (`paths`) です。
`route` は `path` (既定) か `domain` とします。
読むのは、承認した内容と一致する設定だけです。

同一 Origin の経路では、Worktree の名前への要求のうち、パスが `paths` のいずれかの下にあるものだけを変換します。
`/api` は `/api` と `/api/` 以下を含み、`/apis` を含みません。
要求では、Origin を統一 Origin にし、付いていなければ付与します。
Referer は、付いていればパスとクエリを保ったまま前を統一 Origin に置き換え、付いていなければ付けません。
応答では、ブラウザが Origin を送っていれば、`Access-Control-Allow-Origin` をその値へ書き戻して `Vary: Origin` を付けます。
`Set-Cookie` からは Domain 属性を除き、`SameSite=None` で `Secure` のないものには `Secure` を足します。
プリフライトも、同じ規則で変換します。

変換するのは、jiyu が配っているページからの要求に限ります。
Origin があれば Origin が、なければ Referer が jiyu の名前で、要求先と同じプロジェクトの名前であることを求めます。
どちらもなければ、`Sec-Fetch-Site` が `cross-site` でないことを求めます。

デーモンは、稼働中の開発サーバーの名前ごとに、その Worktree の承認済みの設定から変換の表を作り、プロキシへ渡します。
表は、開発サーバーの増減、承認の変化、およびプロジェクト設定の読み直し ([設計](../design/README.md)) で内容が変わったときに作り直します。

予約ポートの宣言は、利用者自身の設定ファイルにあるものを、名前の順に先に並べます。
承認済みのプロジェクト設定にあるものを、承認した時刻の順に続けます。
番号は、先のものに与えます。
同じ名前のプロジェクトの Worktree は、同じ番号を宣言しても一つの宣言とします。
デーモンの稼働中に承認が増えたときも、そのとき新たに宣言されたポートを、空いていれば確保します。

`route = "domain"` のプロジェクトでは、同一 Origin の経路の変換を行いません。
ブラウザが API のドメインを直接使う経路は、[ADR 0013](0013-browser-scoped-proxy-intercept.md) のインターセプトの上に作ります。

## 根拠

すべての要求の Origin を統一 Origin にすると、アプリ自身の Origin の検査が壊れます。
Next.js の Server Actions は、Origin を `Host` と突き合わせて、食い違う要求を拒みます。
開発サーバーの多くは、HMR の WebSocket の Origin を確かめます。
API へ通じるパスはプロジェクトごとに決まっており、jiyu が推測するより、設定に一行で書く方が誤りません。

ブラウザは同一 Origin の GET と HEAD に Origin を付けないため、同一 Origin の経路では付与が主になります (ADR 0008)。
Referer を付けないのは、ブラウザが Referrer-Policy に従って送らなかったものを、jiyu が作って送ることになるためです。

jiyu の名前には、どのサイトのページからでもループバックへ要求が届きます。
別のサイトからの要求に API が信頼する Origin を名乗らせると、そのサイトに利用者のクッキー付きの応答を渡すことになります。
`Referrer-Policy: no-referrer` のページや、アドレスバーに打った URL は、Origin も Referer も持ちません。
HTTPS のページでは主要なブラウザが `Sec-Fetch-Site` を付けるため、別のサイトからの要求はそれで見分けることができます。

API の `Set-Cookie` は、API 自身のドメインか、統一 Origin の `localhost` を Domain に書くことがあります。
Worktree の名前のページでは、ブラウザはどちらも拒みます。
Domain を除けば、クッキーはその Worktree の名前だけのものになり、Worktree の間でログインが混ざりません。
`SameSite=None` には `Secure` が要りますが、統一 Origin が `http` であるため、API が付けないことがあります。
Worktree の名前は HTTPS なので、`Secure` を足してもクッキーは届きます。
`SameSite` のそれ以外の値は変えません。
同一 Origin の経路では要求が同じ Origin から出るため、`Lax` と `Strict` は本番と同じように働きます。

承認した後で設定が変わったら、承認が要る機能は止めます (ADR 0016)。
pull による書き換えは開発サーバーの増減を伴わないため、ファイルを見に行かなければ気付けません。
稼働中の Worktree は最大 50 で、`stat` の費用はグローバル設定のファイルを見るのと同じ桁に収まります。

利用者自身の設定ファイルの宣言は、承認済みのものより先とします。
承認を要さず、利用者が書いた時点で有効なためです。
承認した時刻は、承認の記録が持っています (ADR 0031)。

統一 Origin によく使われる `http://localhost:3000` は、Next.js の開発サーバーの既定のポートでもあります。
承認した後で起動した開発サーバーがそのポートを取ると、デーモンを起動し直すまで統一 Origin を確保できません。

## 帰結

`paths` を書かなければ、同一 Origin の経路では何も変換しません。

承認した後で設定を書き換えると、数秒のうちに変換が止まり、`jiyu ls` が承認し直しを促します。
一度確保したポートは、設定が変わっても、デーモンが止まるまで確保し続けます。
確保が誰からも通信を取り上げないためです。

API の応答の `Location` は書き換えません。
統一 Origin へ戻る転送は、予約ポートが受け取ります ([ADR 0020](0020-auth-redirect-routing.md))。

ブラウザが API のドメインを直接使う経路は、統一 Origin の変換では扱いません。
その経路は、プロジェクト設定の `intercept` による外部 API のインターセプトが受け持ちます ([ADR 0013](0013-browser-scoped-proxy-intercept.md)、[ADR 0039](0039-chromium-profile-for-interception.md))。

## 参照

[統一 Origin を予約ポートの占有とヘッダーの双方向変換で実現する](0008-unified-origin.md)、[承認の記録を、Worktree が共有する Git ディレクトリと内容のハッシュで引き、端末の前の利用者だけが承認する](0031-approval-record.md)。
