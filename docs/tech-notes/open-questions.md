# 実機で検証すべき残課題

- macOS 15 実機での `/etc/resolver/localhost` の有効性（puma-dev の他 TLD 実績から機能すると推定、localhost ドメイン固有の実例は未発見）と、macOS 26 での OS 合成との優先関係
- Safari 実機での `http://*.localhost` の isSecureContext 実測（WebKit ソース上は 2020-11 から trustworthy 扱いを確認済み、詳細は [名前解決](name-resolution.md)）
- macOS でのワイルドカード証明書と完全一致リーフの実ブラウザ動作（コード解釈は確認済み、実測は未実施）
- Bun 1.3 系での `NODE_EXTRA_CA_CERTS` 単独動作の安定性
- macOS の launchd のソケット渡しで、127.0.0.1 限定の 80 / 443 を sudo なしに取得できるか（[標準ポート 80 / 443](privileged-ports.md) はブログ記述のみで実測未実施、取得できない場合は標準ポートの有効化が LAN 公開を伴う）
- LaunchAgent として動くデーモンにローカルネットワーク許可を与える経路（[デーモン常駐](daemon.md) の UX 不安定は推測にとどまる）
- Linux での予約ポートの bind 挙動（macOS ではワイルドカード bind が予約と同居することを実機確認済み、詳細は [ポート検知とプロセス特定](port-detection.md)）
- LAN 上の別端末からの多ラベル `.local` 名の解決可否と、Linux の Avahi での多ラベル登録可否（macOS / Bonjour では登録・解決とも実機確認済み、詳細は [名前解決](name-resolution.md)）
- ローカルで信頼させた Root CA と中間 CA の名前制約を、macOS の信頼評価、Chrome、Firefox が実際に適用するか（[ADR](../adr/0015-ca-name-constraints.md)）
- zsh、bash、fish のフックで設定した CA 環境変数が、各ランタイムの SSR からの fetch に効くか（[ADR](../adr/0009-ssr-ca-env.md)）
- ad hoc 署名の最小 app bundle から UNUserNotificationCenter で通知を出し、クリックを受け取れるか（[ADR](../adr/0019-macos-app-bundle.md)）と、同じ bundle で LaunchAgent のデーモンにローカルネットワーク許可を与えられるか
- AI コーディングエージェント（Claude Code など）がコマンドを実行する非対話のシェルで、`.zshenv` と `config.fish` に置いた判定が読まれ、起動時の作業ディレクトリが Worktree になっているか（[ADR](../adr/0009-ssr-ca-env.md)）
