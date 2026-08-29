# 実機で検証すべき残課題

- macOS 15 実機での `/etc/resolver/localhost` の有効性（puma-dev の他 TLD 実績から機能すると推定、localhost ドメイン固有の実例は未発見）と、macOS 26 での OS 合成との優先関係
- Safari 実機での `http://*.localhost` の isSecureContext 実測（WebKit ソース上は 2020-11 から trustworthy 扱いを確認済み、詳細は [名前解決](name-resolution.md)）
- macOS でのワイルドカード証明書と完全一致リーフの実ブラウザ動作（コード解釈は確認済み、実測は未実施）
- Bun 1.3 系での `NODE_EXTRA_CA_CERTS` 単独動作の安定性
