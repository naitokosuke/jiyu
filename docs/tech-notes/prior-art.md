# 競合と差別化

## 直接競合

直接の競合には、portless、Coasts、worktree 管理ツール (worktrunk など) があります。

Vercel Labs の portless は 2026-02 に公開され、既に大きな支持を集めています。
portless は、linked worktree のブランチ名をサブドメインの前に置いて URL を割り当てます。
方式は、portless 経由でコマンドを起動して PORT を注入するラッパー型で、走行中のサーバーを自動では検知しません。

Coasts は、worktree ごとに Docker でフル環境を複製する重量級のツールで、ポートを中心に設計されています。
worktrunk などの worktree 管理ツールはハッシュによるポートの生成だけを行い、URL の割り当てやプロキシの機能を持ちません。

* https://github.com/vercel-labs/portless
* https://github.com/coast-guard/coasts

## 参照すべき先行例

OrbStack は対象がコンテナに限られますが、ポートの自動検知、ドメインの自動付与、自動の HTTPS を最も完成させています。
特に、初回の接続時にプローブでポートを検出する方式が参考になります。
localias は、リポジトリルートからの設定の探索、mDNS による LAN 共有、必要なときだけ sudo を使う設計が jiyu に近いツールです。
mitmproxy は、明示プロキシ、CONNECT の傍受、mitm.it での CA 配布の UX について先行例になります。

## 縮退モードの比較

2026-08-29 に、信頼ストアへの登録が拒否された場合と失敗した場合の挙動を、sptth、portless、slim、Caddy で比較調査しました。
設計された縮退モードを持つのは Caddy だけです。

sptth は、登録に失敗すると起動自体が失敗します。
slim は初回の起動が失敗し、portless は trust のコードパスが exit 1 します。
slim は失敗後の再実行で信頼状態を再検証しないため、未信頼の CA のまま成功を表示して動き続けます。
slim には「✓ 表示なのに信頼されておらず、doctor が検出しても修復コマンドがない」という報告が open のまま残っています。

portless は 2026-09-16 時点のソース (05d8a9a) で、プロキシを起動するコマンドのたびに `security verify-cert` などで信頼状態を検証し、未信頼なら登録を試みます。
拒否は記録されないため、拒否した利用者にも毎回登録を試みます。

Caddy は、登録の失敗をエラーログに残すだけで稼働を続けます。
`skip_install_trust` で明示的にスキップでき、`caddy trust` / `caddy untrust` で再試行と撤去ができます。
設定をロードするたびに信頼状態を検証し、未信頼のときだけ再登録します。
登録の対象は、OS のストアに加えて NSS (Firefox) と Java のキーストアにも及びます。
jiyu はこの方式を、縮退時の稼働継続、明示的なスキップの設定、`jiyu trust` / `untrust`、冪等な信頼の検証、未信頼状態の常時表示という要件として取り込みました。

sptth、portless、slim は Linux の NSS (Firefox と Chromium) への登録を持たず、Caddy だけが `certutil` 経由で登録を試みます。
jiyu の `certutil` 対応は、この先行例に倣います。

* https://github.com/Jxck/sptth
* https://github.com/nilbuild/slim/issues/24
* https://github.com/vercel-labs/portless/issues/336
* https://github.com/vercel-labs/portless/blob/main/packages/portless/src/certs.ts
* https://raw.githubusercontent.com/caddyserver/caddy/master/modules/caddypki/pki.go
* https://github.com/caddyserver/caddy/issues/4248

Caddy と sptth の挙動は「確認できた」(ソースコードと issue の一次情報) です。
portless と slim が未信頼のまま動き続ける挙動はコードパスからの推定で、実行しての検証はしていません。

## 故障史からの教訓

同種のツールは、OS の変更やフレームワークの制約で繰り返し故障してきました。

* puma-dev は、macOS 15 で DNS が止まり、Sierra で証明書の信頼が外れました。
* localias は、Sequoia の multicast の許可の変更で、mDNS への対応を迫られました。
* portless には、ブランチ名をサニタイズせずに `/etc/hosts` へ渡してコマンドインジェクションを招いた時期と、弱い署名の証明書を発行した時期がありました。
* 同種のツールのほぼすべてが、Vite の `allowedHosts` によってプロキシ経由のアクセスを拒否される問題を踏んでいます。

jiyu はこれらを、`jiyu doctor` と `jiyu doctor --fix` による修復、ブランチ名のサニタイズ、SHA-256 以上の署名、フレームワークとの互換という要件に反映しました。

* https://github.com/puma/puma-dev/issues/345
* https://github.com/peterldowns/localias
