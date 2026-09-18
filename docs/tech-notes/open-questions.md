# 実機で検証すべき残課題

検証済みの事項の方法と結果は[実機検証の記録](verification-2026-09.md)にある

## 未検証

- macOS 15 実機での `/etc/resolver/localhost` の有効性（puma-dev の他 TLD 実績から機能すると推定、localhost ドメイン固有の実例は未発見）と、macOS 26 以降での OS 合成との優先関係
  macOS 27 は追加設定なしで任意の深さの `*.localhost` を解決することを確認済み
- Safari 実機での `http://*.localhost` の isSecureContext 実測（WebKit ソース上は 2020-11 から trustworthy 扱いを確認済み、詳細は [名前解決](name-resolution.md)）
- macOS の launchd のソケット渡しで、127.0.0.1 限定の 80 / 443 を sudo なしに取得できるか（[標準ポート 80 / 443](privileged-ports.md) はブログ記述のみで実測未実施、取得できない場合は標準ポートの有効化が LAN 公開を伴う）
  エージェントの一時登録が作業セッションの権限の方針で拒否されたため、利用者の手元で `tools/probes/launchd-socket.sh`（引数にポート番号、既定は 80）を実行する必要がある
  このスクリプトは一時的なエージェントを登録して応答を確かめ、終了時に必ず取り除く
- LaunchAgent として動くデーモンにローカルネットワーク許可を与える経路（[デーモン常駐](daemon.md) の UX 不安定は推測にとどまる）
  デーモンを app bundle の実行ファイルとして起動する方式（[ADR](../adr/0019-macos-app-bundle.md)）で許可を得られるかを含む
- Linux での予約ポートの bind 挙動（macOS ではワイルドカード bind が予約と同居することを実機確認済み、詳細は [ポート検知とプロセス特定](port-detection.md)）
- LAN 上の別端末からの多ラベル `.local` 名の解決可否と、Linux の Avahi での多ラベル登録可否（macOS / Bonjour では登録・解決とも実機確認済み、詳細は [名前解決](name-resolution.md)）
- Chrome と Firefox が、ローカルで信頼させた Root CA と中間 CA の名前制約を適用するか（macOS の信頼評価、Node.js、Bun は適用を確認済み、[ADR](../adr/0015-ca-name-constraints.md)）
- 信頼ストアに登録した Root CA に対して、macOS の信頼評価が CT（証明書の透明性）を要求しないか
  評価時にアンカーを渡す方法では SCT の不足が報告された
- 実ブラウザでのワイルドカード証明書と完全一致リーフの表示（macOS の信頼評価での照合は確認済み）
- Bun 1.3 系での `NODE_EXTRA_CA_CERTS` 単独動作（1.4.2 は確認済み）と、Python の `SSL_CERT_FILE` と `REQUESTS_CA_BUNDLE`（[ADR](../adr/0009-ssr-ca-env.md)）
- ad hoc 署名の app bundle からの、通知の許可の要求、通知の表示、クリックの受け取り（bundle の識別子の取得と許可状態の取得は確認済み、[ADR](../adr/0019-macos-app-bundle.md)）
- Claude Code 以外の AI コーディングエージェント（Codex CLI、Cursor など）がコマンドを実行するシェルの起動方法

## 検証済み

- 名前制約の適用（macOS の信頼評価、Node.js 26.9.0、Bun 1.4.2）
- macOS 27 の信頼評価でのワイルドカードの照合
- Node.js、Bun、Deno の CA 環境変数と、macOS の Go 1.26.7 が `SSL_CERT_FILE` を無視すること
- Claude Code のコマンド実行で `.zshenv` と `chpwd` フックが働くこと、fish の `config.fish` と `PWD` の変化を契機とする関数が働くこと、bash の非対話シェルが `BASH_ENV` なしでは何も読まないこと
- macOS 27 での多ラベルの `*.localhost` の解決
