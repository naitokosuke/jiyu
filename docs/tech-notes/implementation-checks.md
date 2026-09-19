# 実装時に確認する事項

実機でしか確かめられない事項と、その結果ごとの決定をまとめる
どの事項も、結果がどちらであっても要件を満たすように決定を先に定めてあり、未決定の事項は残っていない
確認の結果によって変わるのは、どちらの経路を既定にするかと、`jiyu doctor` の表示だけである

すでに確かめた事項の方法と結果は[実機検証の記録](verification-2026-09.md)にある

## macOS 15 以前での `/etc/resolver/localhost`

macOS 26 以降は追加設定なしで任意の深さの `*.localhost` を解決する（macOS 26.5.2 と 27.0 で確認済み）
そのため macOS 26 以降では `/etc/resolver/localhost` を設置しない
OS の合成と resolver の定義のどちらが優先されるかは問題にならない

macOS 15 以前では、`jiyu init` で `/etc/resolver/localhost` を設置し、`jiyu doctor` で実際に名前が解決されるかを確かめる

- 解決される場合は、そのまま使う
- 解決されない場合は、Chrome と Firefox は内蔵の解決で使えるため縮退として表示し、Safari、curl、SSR のために `jiyu hosts add` を案内する

## launchd のソケット渡しで 127.0.0.1 の 80 / 443 を取得できるか

`tools/probes/launchd-socket.sh` で確かめる

- 取得できる場合は、利用者の LaunchAgent だけで、sudo なしにループバックの 80 と 443 を使う
- 取得できない場合は、`jiyu init` で管理者の認可を一度求め、システム側の LaunchDaemon に launchd が bind したソケットを jiyu へ渡させる（[ADR 0006](../adr/0006-standard-ports.md)）

どちらの結果でも、`jiyu init` を終えたあとの URL にはポート番号が付かない
結果によって変わるのは、`jiyu init` で管理者の認可を求めるかどうかだけである

LaunchDaemon の経路で、launchd が root として bind したソケットを利用者の権限で動くジョブに渡せることも、あわせて実装時に確かめる
渡せない場合は、ループバックに限った標準ポートを macOS では取得できないことになり、`:8443` の URL へ縮退して `jiyu doctor` にその旨を示す

## app bundle からの通知のクリック

ad hoc 署名の app bundle が通知センターを得られることは確認済みである
通知の許可の要求、表示、クリックの受け取りは、画面上の操作を要するため実装時に確かめる

- クリックを受け取れる場合は、クリックで URL をコピーする
- 受け取れない場合は、通知に URL を表示するだけにとどめ、コピーは `jiyu watch` と `jiyu ls` から行う（[ADR 0019](../adr/0019-macos-app-bundle.md)）

## app bundle として動くデーモンのローカルネットワーク許可

同一ネットワークへの公開（拡張機能）でだけ問題になる

- 許可を得られる場合は、`.local` の名前を広告する
- 得られない場合は、許可を要さない、IP アドレスを直接指定した URL へ縮退する（[ADR 0012](../adr/0012-lan-mdns.md)）

## Linux の Avahi での `.local` 名の登録

単一ラベルの名前に限るため、mDNS の標準の範囲で登録できる見込みである

- 登録できる場合は、そのまま使う
- 登録できない環境（Avahi が動いていないなど）では、IP アドレスを直接指定した URL へ縮退し、`jiyu doctor` に原因を示す

## Linux での予約ポートの同居

後発のプロセスが予約ポートと同じ番号で同居できるかは OS の bind の実装による
jiyu は同居を実行時に検知して扱うため、結果によって振る舞いは変わらない（[ADR 0008](../adr/0008-unified-origin.md)）

## 置き換え型の CA 環境変数を使うランタイム

Python（`SSL_CERT_FILE`、`REQUESTS_CA_BUNDLE`）と Ruby を、実装時の結合テストで確かめる

- 効く場合は、対応ランタイムとして `jiyu doctor` に示す
- 効かない場合は、信頼ストアへの登録を併用する経路（pip 24.2 以降の truststore など）を `jiyu doctor` に示す（[ADR 0009](../adr/0009-ssr-ca-env.md)）

Bun は 1.4.2 で確認済みで、下限は変更履歴に基づき 1.2.3 以上かつ 1.3 系なら 1.3.2 以上とする

## Claude Code 以外の AI コーディングエージェントのシェル

zsh と fish は、起動のたびに読まれる設定ファイルで変数を設定するため、エージェントの種類によらず効く
bash の非対話シェルは確実な経路がないため、`jiyu run` を案内する
エージェントがどのシェルを使うかは実装時に代表的なもの（Codex CLI、Cursor など）で確かめ、結果を `jiyu doctor` の案内に反映する
