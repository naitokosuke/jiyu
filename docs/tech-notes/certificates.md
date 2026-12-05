# 証明書と信頼ストア

## macOS の信頼登録

macOS で CA を信頼ストアに登録するには、GUI の認可ダイアログが必須です。
Big Sur (11.0.1) 以降、`security add-trusted-cert` や信頼設定の変更は、sudo だけでは完結しなくなりました。
回避策の `security authorizationdb write com.apple.trust-settings.admin allow` が長く使われてきましたが、Sequoia (15) で塞がれました。
GitHub Actions の macos-15 ランナーでも回避策の失敗が再現報告され、修正されないまま閉じられています。

Apple の DTS は、これを意図的なセキュリティ強化だと回答しています。
サポートされる無人の経路は MDM プロファイル (com.apple.security.root ペイロード) だけだと明言しています。
Tahoe (26) での追加の変更は確認できませんでした。

* https://developer.apple.com/forums/thread/671582
* https://github.com/actions/runner-images/issues/11893
* https://github.com/actions/runner-images/issues/12438

確度は「確認できた」(Apple DTS の回答と Actions ランナーの再現報告) です。
要件は「初回に GUI 認可ダイアログを一度提示する」とし、無人の環境では手動の信頼に縮退します。

## Linux システムストア

Linux のシステムストアは、配置先と更新コマンドがディストリビューションごとに異なります。

* Debian と Ubuntu は、`/usr/local/share/ca-certificates/` に置いて `update-ca-certificates` を実行します。
* Fedora と RHEL は、`/etc/pki/ca-trust/source/anchors/` に置いて `update-ca-trust extract` を実行します。
* Arch は `trust anchor` を使用します。

いずれも root が必要です。

システムストアに入れても、Mozilla と Google が配布する Firefox と Chromium はこれを読みません。
ただし、Red Hat 系の再パッケージ版の Firefox は、システムの CA ストアと統合されています。
Mozilla 側は、p11-kit の PKCS#11 モジュールを登録しても同等のことができると案内しています。

* https://github.com/FiloSottile/mkcert/blob/master/truststore_linux.go
* https://bugzilla.mozilla.org/show_bug.cgi?id=1600509

確度は「確認できた」です。
再パッケージ版の挙動は Mozilla のコメントに基づくもので、実機では確認していません。

## Firefox と Chromium

Firefox は 120 (2023-11) 以降、Windows、macOS、Android で、OS にユーザーが追加した trust anchor を既定でインポートします。
Linux ではこの機構が実装されておらず、Bug 1600509 は WONTFIX です。
Linux では、`certutil` でプロファイルの cert9.db に登録するか、enterprise policies の証明書インストールを使用します。

Chromium は Linux で NSS Shared DB を使用します。
M146 以降の既定は `~/.local/share/pki/nssdb` で、既存の `~/.pki/nssdb` があればそちらを使用します。
`certutil` での登録に root は不要ですが、`certutil` 自体の導入が必要です。

* https://www.firefox.com/en-US/firefox/120.0/releasenotes/
* https://bugzilla.mozilla.org/show_bug.cgi?id=1600509
* https://chromium.googlesource.com/chromium/src/+/main/docs/linux/cert_management.md

確度は「確認できた」です。
cert9.db を直接書き込む Rust の crate は見つからなかったため、外部コマンドの `certutil` に依存するのが現実的です。

## rcgen と rustls

rcgen 0.14 は、CA 証明書とリーフ証明書を発行できます。
`SanType::DnsName` には、ワイルドカードの文字列を渡すことができます。
RSA 鍵を生成できるのは aws-lc-rs バックエンドだけで、ECDSA と Ed25519 の鍵は生成できます。

rustls 0.23 の `ResolvesServerCert` は、SNI から server_name を取得し、その場で証明書を返すことができます。
resolve は同期呼び出しのため、CPU だけで完結する「その場で署名」の方式に適合します。

3 つの OS と Firefox の NSS を網羅する、成熟した Rust 製の mkcert 相当のものは存在しません。

* https://docs.rs/rcgen/latest/rcgen/
* https://docs.rs/rcgen/latest/rcgen/struct.KeyPair.html
* https://docs.rs/rustls/latest/rustls/server/trait.ResolvesServerCert.html

確度は「確認できた」です。

## ワイルドカードの制約

ワイルドカード証明書には、ローカルの CA で発行しても逃れられない制約があります。
名前の照合が、信頼チェーンとは独立に行われるためです。
ワイルドカードは、左端の 1 ラベルにだけマッチします。

Chrome は、実効 TLD (未知の TLD を含む) の直下のワイルドカードを拒否します。
Firefox は、ワイルドカードの後に最低 2 つのラベルを要求します。
そのため `*.localhost` は両方が拒否し、実効 TLD より深い `*.<branch>.localhost` は両方が受理します。
`a.b.localhost` を覆うには、`*.b.localhost` が必要です。

* https://raw.githubusercontent.com/chromium/chromium/main/net/cert/x509_certificate.cc
* https://raw.githubusercontent.com/mozilla/gecko-dev/master/security/nss/lib/mozpkix/lib/pkixnames.cpp

この制約はコードに基づく解釈として確認でき、macOS 27 の信頼評価でも同じ結果を確かめました ([実機検証の記録](verification-2026-09.md))。
SNI ごとに完全一致のリーフ証明書を発行すればワイルドカードの制約を回避できるため、jiyu はこれを基本方式とします。
