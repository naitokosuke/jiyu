# SSR ランタイムの CA 環境変数

## 追加型

Node.js の `NODE_EXTRA_CA_CERTS` は既定 CA を拡張し、組み込み fetch（undici）と https の双方に効く
Bun は 1.1.22 で対応したが、バンドル PEM は 1.2.3 で、system CA 回帰は 1.3.2 で修正された
Deno の `DENO_CERT` は選択中のストアに追加する

- https://nodejs.org/api/cli.html#node_extra_ca_certsfile
- https://bun.sh/blog/bun-v1.2.3
- https://bun.com/blog/bun-v1.3.2

確度は確認できた
Bun は下限を 1.2.3 以上かつ 1.3 系なら 1.3.2 以上とするのが安全

## 置換型

Python（`SSL_CERT_FILE` と `REQUESTS_CA_BUNDLE`）、Go（`SSL_CERT_FILE`）、Ruby（`SSL_CERT_FILE`）、curl（`CURL_CA_BUNDLE`）はいずれも既定を置換する
ローカル CA 単体を渡すと公開 API 呼び出しが検証に失敗するため、システム CA との連結バンドルが要る
Go は macOS で長らく環境変数を無視しており、尊重するのは 2026-08-19 リリースの 1.27 以降である
Java は環境変数で信頼を差し込めず keytool が要る

- https://docs.openssl.org/master/man7/openssl-env/
- https://go.dev/doc/go1.27
- https://requests.readthedocs.io/en/latest/user/advanced/#ssl-cert-verification

確度は確認できた

## 連結バンドルの生成元

macOS の `/etc/ssl/cert.pem` は存在するがユーザー追加 CA を含まない
ユーザー追加 CA も含めるには `security find-certificate -a -p` の出力を使う
ローカル実機（macOS 26.5.2）で `/etc/ssl/cert.pem` が 128 証明書、システムルートが 158 証明書、System.keychain のユーザー追加分が別途あることを確認した
pip は 24.2 以降 truststore 経由でシステム証明書と certifi を併用するため、OS ストア登録が代替経路になる

確度は確認できた（ローカル実機）

## 実機での確認

2026-09-19 に macOS 27 で、Node.js 26.9.0 と Bun 1.4.2 が `NODE_EXTRA_CA_CERTS` だけで、Deno 2.9.6 が `DENO_CERT` だけでローカルの CA を信頼することを確認した
Deno では、同じ設定のまま公開サイトの取得も失敗しないことを確認した
macOS の Go 1.26.7 は、`SSL_CERT_FILE` に何を渡しても無視した
詳細は[実機検証の記録](verification-2026-09.md)にある
