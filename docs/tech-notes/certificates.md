# 証明書と信頼ストア

## macOS の信頼登録

Big Sur（11.0.1）以降、`security add-trusted-cert` や信頼設定の変更は sudo だけでは完結せず、GUI の認可ダイアログが必須になった
回避策 `security authorizationdb write com.apple.trust-settings.admin allow` が長く使われてきたが、Sequoia（15）で塞がれた
GitHub Actions の macos-15 ランナーでも回避策の失敗が再現報告され、修正されないまま閉じられている
Apple の DTS はこれを意図的なセキュリティ強化と回答し、サポートされる無人経路は MDM プロファイル（com.apple.security.root ペイロード）のみと明言している
Tahoe（26）での追加変更は確認できなかった

- https://developer.apple.com/forums/thread/671582
- https://github.com/actions/runner-images/issues/11893
- https://github.com/actions/runner-images/issues/12438

確度は確認できた（Apple DTS の回答と Actions ランナーの再現報告）
要件は「初回に GUI 認可ダイアログを一度提示する」とし、無人環境は手動信頼へ縮退する

## Linux システムストア

配置先と更新コマンドはディストリで異なる
Debian と Ubuntu は `/usr/local/share/ca-certificates/` に置き `update-ca-certificates`、Fedora と RHEL は `/etc/pki/ca-trust/source/anchors/` に置き `update-ca-trust extract`、Arch は `trust anchor` を使う
いずれも root を要する
システムストアに入れても、Mozilla と Google が配布する Firefox と Chromium はこれを読まない
ただし Red Hat 系の再パッケージ版 Firefox はシステム CA ストアと統合されており、p11-kit の PKCS#11 モジュール登録でも同等のことができると Mozilla 側が案内している

- https://github.com/FiloSottile/mkcert/blob/master/truststore_linux.go
- https://bugzilla.mozilla.org/show_bug.cgi?id=1600509

確度は確認できた
再パッケージ版の挙動は Mozilla のコメントに基づき、実機では未確認

## Firefox と Chromium

Firefox は 120（2023-11）以降、Windows、macOS、Android で OS のユーザー追加 trust anchor を既定でインポートする
Linux はこの機構が未実装で、Bug 1600509 は WONTFIX である
Linux では `certutil` でプロファイルの cert9.db に登録するか、enterprise policies の証明書インストールを使う
Chromium は Linux で NSS Shared DB を使い、M146 以降の既定は `~/.local/share/pki/nssdb`、既存の `~/.pki/nssdb` があればそちらを使う
`certutil` 登録は root 不要だが `certutil` 自体の導入が要る

- https://www.firefox.com/en-US/firefox/120.0/releasenotes/
- https://bugzilla.mozilla.org/show_bug.cgi?id=1600509
- https://chromium.googlesource.com/chromium/src/+/main/docs/linux/cert_management.md

確度は確認できた
cert9.db を直接書く Rust crate は見つからず、`certutil` 外部コマンド依存が現実解である

## rcgen と rustls

rcgen 0.14 は CA 証明書とリーフ証明書を発行でき、`SanType::DnsName` にワイルドカード文字列を渡せる
RSA 鍵の生成は aws-lc-rs バックエンドに限られ、ECDSA と Ed25519 は生成できる
rustls 0.23 の `ResolvesServerCert` は SNI から server_name を取り、その場で証明書を返せる
resolve は同期呼び出しのため、CPU のみで完結する「その場で署名」に適合する
3 OS と Firefox の NSS を網羅する成熟した Rust 製 mkcert 相当は存在しない

- https://docs.rs/rcgen/latest/rcgen/
- https://docs.rs/rcgen/latest/rcgen/struct.KeyPair.html
- https://docs.rs/rustls/latest/rustls/server/trait.ResolvesServerCert.html

確度は確認できた

## ワイルドカードの制約

名前照合は信頼チェーンと独立に行われ、ローカル CA 発行でも逃れられない
ワイルドカードは左端 1 ラベルにのみマッチする
Chrome は実効 TLD（未知 TLD 含む）直下のワイルドカードを拒否し、Firefox はワイルドカードの後に最低 2 ラベルを要求する
このため `*.localhost` は双方が拒否し、`*.<branch>.localhost`（実効 TLD より深い）は受理される
`a.b.localhost` を覆うには `*.b.localhost` が要る

- https://raw.githubusercontent.com/chromium/chromium/main/net/cert/x509_certificate.cc
- https://raw.githubusercontent.com/mozilla/gecko-dev/master/security/nss/lib/mozpkix/lib/pkixnames.cpp

コードに基づく解釈として確認でき、macOS 27 の信頼評価でも同じ結果を確かめた（[実機検証の記録](verification-2026-09.md)）
SNI ごとに完全一致のリーフを発行すればワイルドカードの制約を回避でき、これを基本方式とする
