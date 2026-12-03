# TLS の鍵交換に X25519MLKEM768 を最初に選び、暗号の実装を aws-lc-rs に揃える

## 状態

採用（[設計の概要](../design/README.md)が暗号の実装を ring に揃えるとしていたのを改める）

## 文脈

jiyu の TLS（ブラウザから受ける側、`jiyu browser` のインターセプトで外の API へつなぐ側）は、ring の provider で鍵交換を X25519 などの古典的なものに限っていた
ring は ML-KEM を実装していない

通信を記録しておき、量子計算機ができたあとで解く攻撃は、署名ではなく鍵交換に当てはまる
ループバックの通信はマシンの外に出ないが、同一ネットワークへの公開（[ADR 0012](0012-lan-mdns.md)、[ADR 0034](0034-network-ca.md)）と、インターセプトから外の API への通信はネットワークを通る
Chrome、Firefox、Safari はすでにハイブリッドの X25519MLKEM768 を送っている

## 決定

暗号の実装を ring から aws-lc-rs へ移し、rustls、tokio-rustls、hyper-rustls、rcgen のすべてで aws-lc-rs を選ぶ
rustls の `prefer-post-quantum` で、鍵交換の第一候補を X25519MLKEM768 とする
X25519MLKEM768 を送らない相手とは、これまでどおり X25519 などで交換する

署名は ECDSA P-256 のままとする（[ADR 0043](0043-ca-key-in-secure-enclave.md)）

## 根拠

ring を残して ML-KEM を足す道もあった
RustCrypto の `ml-kem` と ring の X25519 を組み合わせ、rustls の `SupportedKxGroup` を自分で書く形である
これは、鍵共有の連結の順序や長さの検査といった、間違えても互いに通信できてしまう部分を jiyu が持つことになる
aws-lc-rs では、ハイブリッドの組み立ては rustls 自身が持ち、主要なブラウザとの相互接続で使われている
ML-KEM の実装は、C を CBMC で、アセンブリを HOL Light で検証した mlkem-native を取り込んだものである

二つの暗号の実装を同時に入れることはしない（[設計の概要](../design/README.md)）
rustls はプロセス全体の実装を一つに決められないと異常終了し、C の暗号ライブラリを二つビルドすることにもなる

代わりに払うもの（Apple Silicon、release ビルドで測定）

- バイナリ：15,315,664 バイトから 16,828,720 バイトへ、約 1.5 MB 増える
- ビルド：aws-lc-sys の C をビルドする分、初回のビルドが長くなる
- ライセンス：aws-lc-sys は ISC、Apache-2.0、MIT、BSD-3-Clause の組み合わせで、`deny.toml` の許可の範囲に収まる

aws-lc-rs も ring と同じく対象向けに C をビルドするため、Linux のランナーから macOS 向けに型検査できるのは、これまでどおり `jiyu-platform` だけである

## 帰結

X25519MLKEM768 を送るブラウザと jiyu の間の通信は、ハイブリッドの鍵交換で守られる
古典的な側か ML-KEM の側の一方が破られても、もう一方が残る
ring 固有の API を使っていた箇所（ダイジェスト、署名の検証）は、同じ形の aws-lc-rs の API に置き換えた
