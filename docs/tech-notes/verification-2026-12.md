# 実機検証の記録 (2026-12-31)

このノートは、[実装時に確認する事項](implementation-checks.md)と設計の「残っている懸念」に残っていた事項を、2026 年 12 月に確かめた方法と結果の記録です。
macOS の事項は 1 台の実機で、Linux の事項はその Mac の上の仮想マシンで確かめました。
仮想マシンで確かめたものは、実機で確かめたものと分けて書きます。

## 環境

* macOS 27.2.1 (ビルド 26B131)、Apple Silicon (Mac mini)
* アプリケーションファイアウォールは有効、ステルスモードは無効
* jiyu はこのリポジトリからビルドしたもので、app bundle の署名は ad hoc
* Node.js 26.15.1、Chrome 159.0.8154.113 (ヘッドレス)
* Vite 8.4.6 と React 19.3.1、Next.js 16.5.3
* Lima 2.3.0 の仮想マシン (aarch64)
  * Ubuntu 24.04.5 (カーネル 6.8、systemd 255)
  * Fedora 45 Cloud (カーネル 7.2.11、SELinux は Enforcing)

仮想マシンでは、Lima が 0 にしている `net.ipv4.ip_unprivileged_port_start` を 1024 に戻してから確かめました。
戻さないと、capability が無くても 80 と 443 を bind できてしまうためです。

## Linux の標準ポート (仮想マシン)

Ubuntu と Fedora の仮想マシンで、`jiyu init`、`jiyu doctor`、`jiyu doctor --fix`、`jiyu uninstall` を順に実行しました。
実機の Linux では確かめていません。

* `jiyu init --yes` は、sudo で複製に `cap_net_bind_service` を付け、systemd の利用者のサービスを起動しました。
  デーモンは `127.0.0.1` と `::1` の 80 と 443 を bind し、割り当てた URL は IPv4 と IPv6 のどちらでも 200 を返しました。
* 開発サーバーを先に起動してから `jiyu init --yes` を実行すると、終わりにその URL が一覧に出ました。
* `jiyu doctor` は終了コード 0 で終わり、信頼ストアとクライアントの行は「対象外」として示されました。
* `setcap -r` で capability を外してデーモンを再起動すると、`jiyu doctor` は bind の失敗 (EACCES) を理由として示し、デーモンは 8480 と 8443 で動き続けました。
  `jiyu doctor --fix --yes` は capability を付け直し、標準ポートが戻りました。
* Ubuntu では、仮想マシンの再起動のあともサービスが起動し、標準ポートを持っていました。
* Ubuntu では、root のプロセスが 80 を持っている間は縮退し、そのプロセスが終わると約 40 秒で標準ポートを取り戻しました。
* `jiyu uninstall` は、データと状態のディレクトリ、ユニットファイル、シェルのフックの行を取り除きました。
  80 と 443 を待ち受けるものは残らず、開発サーバーは自分のポートで応答を続けました。
* SELinux が Enforcing の Fedora でも、capability を付けた複製は標準ポートを取得できました。

Ubuntu では、`tld = "test"` も確かめました。
`jiyu doctor --fix --yes` が `.test` の CA を作ってデーモンを再起動し、`jiyu hosts add` が `/etc/hosts` に `127.0.0.1` と `::1` の行を書きました。
`getent` で名前が解決され、`main.shop.test` への HTTPS は証明書の検証を通って 200 を返しました。
`jiyu hosts remove` はその行を取り除きました。

Linux では同一ネットワークへの公開を提供しないため、Avahi への登録は確かめる対象ではなくなりました。
`lan = true` を書くと、`jiyu doctor` が対応していないことを示します ([#1031](https://github.com/naitokosuke/jiyu/issues/1031))。

## 公開の待ち受けと launchd のソケット (macOS)

launchd からループバックの 80 と 443 を受け取ったデーモンは、全インターフェースの 80 と 443 を自分では bind できませんでした ([#1035](https://github.com/naitokosuke/jiyu/issues/1035))。
`SO_REUSEADDR` を付けても `Address already in use` になります。
そこで、公開している間は全インターフェースのソケットも launchd から受け取るようにしました ([ADR 0034](../adr/0034-network-ca.md) の「改定」)。

* `lan = true` を書くと、デーモンは 1 秒以内に LaunchAgent を読み込み直し、`netstat` に `*.80` と `*.443` がループバックのソケットと並んで現れました。
* `lan = false` に戻すと、もう一度読み込み直し、全インターフェースのソケットは無くなりました。
* 読み込み直しの直後に launchd がまだ古いジョブを片付けていると、次の登録が失敗し、ジョブが launchd に残らないことが一度ありました ([#1046](https://github.com/naitokosuke/jiyu/issues/1046))。
  古いジョブが消えるのを待つようにしたあとは、2 秒おきに 3 往復切り替えても、デーモンは毎回動いていました。

## アプリケーションファイアウォール (macOS)

ファイアウォールが有効な状態で公開を有効にしても、受信の許可を求めるダイアログは、確かめた範囲では出ませんでした。
ただし、画面は撮影しておらず、人が画面を見て確かめたものではありません。

`socketfilterfw --listapps` に jiyu の項目は現れませんでした。
この状態で、同じ Mac と Lima の仮想マシンから LAN のアドレスの 443 へ接続すると、TCP の接続は成立しますが、jiyu には届きませんでした。
`netstat -anL` は、待ち受けの未完了の接続を 1 件と示します。
ad hoc 署名の jiyu への受信は、ダイアログが出ないまま止められていると考えられます。
ただし、止めているのがファイアウォールなのか、次の節のローカルネットワークの制限なのかは、切り分けていません。

利用者がシステム設定で jiyu への受信を許可したあとに届くかどうかは、確かめていません。

## ローカルネットワークの許可 (macOS)

確かめた Mac では、ローカルネットワークの設定に `dev.jiyu.app` の項目があり、マルチキャストを拒否する状態でした。
この状態で公開を有効にすると、mDNSResponder は `.local` の名前の登録を受け付け、そのあと何も返しませんでした。
成功も `kDNSServiceErr_PolicyDenied` も届かず、名前は同じ Mac からも解決されません。
同じ登録の処理を端末から実行すると、名前は 1 秒以内に解決されました。

jiyu はこの無応答を成功として扱い、「公開している」と表示していました ([#1048](https://github.com/naitokosuke/jiyu/issues/1048))。
5 秒のあいだ確認が届かない名前を、ローカルネットワークの許可が無いものとして示すようにしたあとは、`jiyu doctor` と `jiyu ls` がその理由を示しました。

app bundle を ad hoc で署名し直したあとに、macOS が許可を求め直すかどうかは、確かめていません。
許可のダイアログは人にしか操作できないためです。
二台目の端末から公開用の名前を解決して開くことも、同じ理由で確かめていません。

## 案内ページから戻ったときの HMR

開発サーバーを止めて案内ページを表示させ、起動し直したあとの画面を、ヘッドレスの Chrome を DevTools のプロトコルで操作して確かめました。
数えたのは、ページの遷移の回数と、ソースを編集してから画面に反映されるまでの時間です。

Vite 8.4.6 と React 19.3.1 では、次のとおりでした。

* 止めている間に手で読み込み直すと、案内ページが表示されました。
  起動し直すと 1.4 秒で元の画面に戻り、余分な遷移はありませんでした。
  そのあとの編集は約 200 ミリ秒で反映され、コンポーネントの状態は保たれました。
* 読み込み直さずに 12 秒止めている間、遷移は起きませんでした。
  起動し直すと Vite 自身の読み込み直しが 1 回起き、そのあとの HMR は働きました。
* 開発サーバー自身が HTTPS で待ち受ける場合も、1.2 秒で戻りました。

Next.js 16.5.3 では、次のとおりでした。

* 止めている間に手で読み込み直すと、起動し直してから 2.7 秒で元の画面に戻り、余分な遷移はありませんでした。
  そのあとの編集は反映され、状態は保たれました。
* 読み込み直さずに開発サーバーを起動し直すと、そのあとの編集は 20 秒待っても反映されませんでした。
  jiyu を通さずに `http://localhost` の開発サーバーへ直接つないだ場合も同じで、Next.js 自身の挙動です。

HMR のクライアントが案内ページの応答を「開発サーバーが戻った」と誤って判断することは、どちらのフレームワークでもありませんでした。

## プロキシを設定した Chrome

Chrome 159 を、届かないプロキシ (`--proxy-server=http://127.0.0.1:9`) を指定して起動しました。
`https://` と `http://` の `*.localhost` の URL は、プロキシを通らずに jiyu へ届きました。
`example.test` と `example.com` は `ERR_PROXY_CONNECTION_FAILED` になりました。

macOS のシステムのプロキシの除外リストは、確かめていません。

## 利用シナリオの通し (macOS)

二つの Worktree を持つリポジトリを一時ディレクトリに作り、要件定義書の利用シナリオを順に実行しました。
`jiyu init`、`jiyu uninstall`、`jiyu trust`、`jiyu untrust` は、管理者の認可のダイアログを伴うため、ここでは実行していません。
デーモンは、すでに設置済みのものを使いました。

* 開発サーバーを起動すると、0.9 秒から 1.9 秒で URL が割り当てられました。
* 開発サーバーのポートが変わっても、URL は変わりませんでした。
* `jiyu run` の中の Node.js は、jiyu の URL を 200 で取得しました。
  変数を渡さない Node.js は `UNABLE_TO_GET_ISSUER_CERT_LOCALLY` で失敗しました。
* `HTTPS_PROXY` があり `NO_PROXY` が無い環境では、`jiyu doctor` がプロキシについての案内を示しました。
* `jiyu ls --all`、`jiyu daemon status`、`jiyu logs`、`jiyu port`、`jiyu cors`、`jiyu register`、`jiyu unregister`、`jiyu watch` は、要件のとおりに動きました。
* デーモンを止めて起動し直しても、URL は変わりませんでした。
* HTTPS で待ち受ける開発サーバーにも URL が割り当てられました。

`jiyu open` と `jiyu browser` は、利用者の画面にウィンドウを開くため、実行していません。
`jiyu self-update` は、配布を止めているため、実行していません。

## 配布物の検証

`jiyu verify-release` に、v0.2.0 の実際のアーカイブと Sigstore のバンドルを渡すと、終了コード 0 で終わりました。
同じものを v0.3.0 として渡すと、終了コード 1 で拒否されました。

リリースのワークフローに加えた、公開の前にバンドルを検証するジョブは、GitHub の上ではまだ一度も動いていません。
配布を止めており、このジョブを加えてからタグを作っていないためです。

## 見つけて直した不具合

確かめる中で見つけた不具合は、issue にしてから直しました。

* Linux で `lan = true` が bind の失敗として報告される ([#1031](https://github.com/naitokosuke/jiyu/issues/1031))
* 出力のパイプが閉じられると panic する ([#1032](https://github.com/naitokosuke/jiyu/issues/1032))
* Linux の `jiyu ls` が、何もできない `jiyu trust` を案内する ([#1033](https://github.com/naitokosuke/jiyu/issues/1033))
* macOS で公開の待ち受けが `0.0.0.0:80` を取れない ([#1035](https://github.com/naitokosuke/jiyu/issues/1035))
* Linux の `jiyu doctor` が常に終了コード 1 で終わる ([#1039](https://github.com/naitokosuke/jiyu/issues/1039))
* X.509 v1 の証明書で HTTPS を待ち受ける開発サーバーに URL が割り当てられない ([#1041](https://github.com/naitokosuke/jiyu/issues/1041))
* `jiyu init` が、すでに動いている開発サーバーを一覧に出さない ([#1043](https://github.com/naitokosuke/jiyu/issues/1043))
* macOS で `lan` を切り替えるとデーモンが残らないことがある ([#1046](https://github.com/naitokosuke/jiyu/issues/1046))
* macOS が広告を捨てているのに「公開している」と表示する ([#1048](https://github.com/naitokosuke/jiyu/issues/1048))

## 実装に関わっていない目でのレビュー

確かめ終えたあと、ここまでの変更を、実装に関わっていないエージェントに読ませました。
読ませたのは差分とその周りのコードで、ビルドも実行もさせていません。
指摘のうち不具合と認めたものは、issue にしてから直しました。

* `lan` の切り替えに伴う読み込み直しが失敗しても、公開を止める向きでは何も表示されない ([#1051](https://github.com/naitokosuke/jiyu/issues/1051))
* 確認の届かない名前が一つあると全体が許可の無い扱いになり、その表示が残り続ける ([#1052](https://github.com/naitokosuke/jiyu/issues/1052))
* launchd が古いジョブを持ったままでも読み込み直しを続ける ([#1053](https://github.com/naitokosuke/jiyu/issues/1053))
* リリースのワークフローが、アクションを動かせるタグで指定している ([#1056](https://github.com/naitokosuke/jiyu/issues/1056))
* X.509 v1 の証明書を読めるのが TLS 1.3 に限られることを、変更履歴が書いていない ([#1058](https://github.com/naitokosuke/jiyu/issues/1058))

この記録と、記録に合わせて書き換えた文書が、確かめた範囲より強く言い切っている箇所も指摘され、直しました。
X.509 v1 の証明書を TLS 1.2 だけで出す開発サーバーには、いまも URL を割り当てられません。

## 検証できなかったもの

次のものは、人の操作か、手元に無い機材を要するため、確かめていません。

* アプリケーションファイアウォールとローカルネットワークの設定で jiyu を許可したあとに、二台目の端末から公開用の名前を開けること
* app bundle を署名し直したあとに、macOS がそれらの許可を求め直すかどうか
* macOS での `jiyu init`、`jiyu uninstall`、`jiyu trust`、`jiyu untrust` の通し
* macOS での `tld = "test"` (resolver の設置と信頼ストアへの登録を伴います)
* macOS 26 と macOS 15 以前、Intel の Mac
* 実機の Linux
* GitHub の上でのリリースのワークフロー
