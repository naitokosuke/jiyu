# SSR ランタイムの CA 環境変数

## 追加型

追加型の環境変数は、既定の CA にローカルの CA を加えます。
Node.js の `NODE_EXTRA_CA_CERTS` は既定の CA を拡張し、組み込みの fetch (undici) と https の両方に効きます。
Bun は 1.1.22 で対応しました。
ただし、バンドルの PEM の問題は 1.2.3 で、system CA の回帰は 1.3.2 で修正されました。
Deno の `DENO_CERT` は、選択中のストアに証明書を追加します。

* https://nodejs.org/api/cli.html#node_extra_ca_certsfile
* https://bun.sh/blog/bun-v1.2.3
* https://bun.com/blog/bun-v1.3.2

確度は「確認できた」です。
Bun の下限は、1.2.3 以上、かつ 1.3 系なら 1.3.2 以上とするのが安全です。

## 置換型

置換型の環境変数は、既定の CA を置き換えます。
該当するのは Python (`SSL_CERT_FILE` と `REQUESTS_CA_BUNDLE`)、Go (`SSL_CERT_FILE`)、Ruby (`SSL_CERT_FILE`)、curl (`CURL_CA_BUNDLE`) です。
ローカルの CA だけを渡すと公開 API の呼び出しが検証に失敗するため、システムの CA と連結したバンドルが必要です。

Go は macOS で長らく環境変数を無視していました。
環境変数を尊重するのは、2026-08-19 にリリースされた 1.27 以降です。
Java は環境変数で信頼を差し込むことができず、keytool が必要です。

* https://docs.openssl.org/master/man7/openssl-env/
* https://go.dev/doc/go1.27
* https://requests.readthedocs.io/en/latest/user/advanced/#ssl-cert-verification

確度は「確認できた」です。

## 連結バンドルの生成元

macOS の `/etc/ssl/cert.pem` は存在しますが、ユーザーが追加した CA を含みません。
ユーザーが追加した CA も含めるには、`security find-certificate -a -p` の出力を使用します。
ローカル実機 (macOS 26.5.2) では、`/etc/ssl/cert.pem` に 128 の証明書、システムルートに 158 の証明書があり、System.keychain にユーザーの追加分が別にあることを確認しました。

pip は 24.2 以降、truststore を通してシステムの証明書と certifi を併用します。
そのため pip に対しては、OS のストアへの登録が連結バンドルの代わりになります。

確度は「確認できた」(ローカル実機) です。

## 実機での確認

2026-09-19 に macOS 27 で、各ランタイムがローカルの CA を信頼するかを確認しました。
Node.js 26.9.0 と Bun 1.4.2 は `NODE_EXTRA_CA_CERTS` だけで、Deno 2.9.6 は `DENO_CERT` だけでローカルの CA を信頼しました。
Deno は、同じ設定のまま公開サイトの取得にも失敗しませんでした。
macOS の Go 1.26.7 は、`SSL_CERT_FILE` に何を渡しても無視しました。
詳細は[実機検証の記録](verification-2026-09.md)にあります。
