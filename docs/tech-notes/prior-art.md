# 競合と差別化

## 直接競合

Vercel Labs の portless は 2026-02 公開で既に大きな支持を集め、linked worktree のブランチ名をサブドメインに前置して URL を割り当てる
方式は「portless 経由でコマンドを起動し PORT を注入する」ラッパー型で、走行中サーバーの自動検知はしない
Coasts は worktree ごとに Docker でフル環境を複製する重量級で、ポート中心の設計である
worktrunk など worktree 管理ツールはハッシュポート生成のみで URL の割り当てやプロキシを持たない

- https://github.com/vercel-labs/portless
- https://github.com/coast-guard/coasts

## 参照すべき先行例

OrbStack はコンテナに限るが、ポートの自動検知、ドメインの自動付与、自動の HTTPS を最も完成させており、初回接続時のプローブでポートを検出する方式が参考になる
localias はリポジトリルートの設定探索と mDNS LAN 共有、必要なときだけ sudo という設計が近い
mitmproxy は明示プロキシと CONNECT 傍受、mitm.it での CA 配布 UX の先行例になる

## 縮退モードの比較

信頼ストアへの登録が拒否された場合と失敗した場合の挙動を 2026-08-29 に sptth、portless、slim、Caddy で比較調査した
設計された縮退モードを持つのは Caddy のみである

sptth は登録失敗で起動自体が失敗し、slim は初回起動が失敗し、portless は trust のコードパスが exit 1 する
slim は失敗後の再実行で信頼状態を再検証しないため、未信頼 CA のまま成功表示で動き続ける
portless は 2026-09-16 時点のソース（05d8a9a）で、プロキシを起動するコマンドのたびに `security verify-cert` などで信頼状態を検証し、未信頼なら登録を試みる
拒否の記録はなく、拒否した利用者にも毎回試みる
slim では「✓ 表示なのに信頼されておらず、doctor が検出しても修復コマンドがない」という報告が open のまま残る

Caddy は登録失敗をエラーログにとどめて稼働を継続し、`skip_install_trust` での明示スキップと `caddy trust` / `caddy untrust` での再試行と撤去を備え、設定ロードのたびに信頼状態を検証して未信頼のときだけ再登録する
登録対象は OS ストアに加え NSS（Firefox）と Java キーストアに及ぶ
この方式を要件（縮退時の稼働継続、明示スキップ設定、`jiyu trust` / `untrust`、冪等な信頼検証、未信頼状態の常時表示）として取り込んだ

sptth、portless、slim は Linux の NSS（Firefox と Chromium）登録を持たず、Caddy だけが `certutil` 経由で試みる
jiyu の `certutil` 対応はこの先行例に倣う

- https://github.com/Jxck/sptth
- https://github.com/nilbuild/slim/issues/24
- https://github.com/vercel-labs/portless/issues/336
- https://github.com/vercel-labs/portless/blob/main/packages/portless/src/certs.ts
- https://raw.githubusercontent.com/caddyserver/caddy/master/modules/caddypki/pki.go
- https://github.com/caddyserver/caddy/issues/4248

確度は Caddy と sptth が確認できた（ソースコードと issue の一次情報）
portless と slim の「未信頼のまま動き続ける」挙動はコードパスからの推定で、実行検証はしていない

## 故障史からの教訓

puma-dev は macOS 15 で DNS が止まり、Sierra で証明書信頼が外れた
localias は Sequoia の multicast 許可変更で mDNS 対応を迫られた
portless はブランチ名を未サニタイズで `/etc/hosts` へ渡してコマンドインジェクションを招き、弱い署名の証明書を発行した時期があった
同種ツールは Vite の `allowedHosts` によるプロキシ経由アクセス拒否をほぼ全員が踏んでいる
これらを要件（`jiyu doctor` と `jiyu doctor --fix` による修復、ブランチ名サニタイズ、SHA-256 以上、フレームワーク互換）に反映した

- https://github.com/puma/puma-dev/issues/345
- https://github.com/peterldowns/localias
