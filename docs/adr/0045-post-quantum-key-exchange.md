# TLS の鍵交換に X25519MLKEM768 を最初に選び、暗号の実装を aws-lc-rs に揃える

## 状態

採用 ([設計の概要](../design/README.md)が暗号の実装を ring に揃えるとしていたのを改める)。

## 文脈

jiyu の TLS は、ring の provider で、鍵交換を X25519 などの古典的なものに限っていました。
ここでの TLS は、ブラウザから受ける側と、`jiyu browser` のインターセプトで外の API へつなぐ側です。
ring は ML-KEM を実装していません。

通信を記録しておき、量子計算機ができたあとで解く攻撃は、署名ではなく鍵交換に当てはまります。
ループバックの通信はマシンの外に出ません。
しかし、同一ネットワークへの公開 ([ADR 0012](0012-lan-mdns.md)、[ADR 0034](0034-network-ca.md)) と、インターセプトから外の API への通信はネットワークを通ります。
Chrome、Firefox、Safari は、すでにハイブリッドの X25519MLKEM768 を送っています。

## 決定

暗号の実装を ring から aws-lc-rs へ移し、rustls、tokio-rustls、hyper-rustls、rcgen のすべてで aws-lc-rs を選びます。
rustls の `prefer-post-quantum` で、鍵交換の第一候補を X25519MLKEM768 とします。
X25519MLKEM768 を送らない相手とは、これまでどおり X25519 などで交換します。

署名は ECDSA P-256 のままとします ([ADR 0043](0043-ca-key-in-secure-enclave.md))。

## 根拠

ring を残して ML-KEM を足す道もありました。
RustCrypto の `ml-kem` と ring の X25519 を組み合わせ、rustls の `SupportedKxGroup` を自分で書く形です。
この形では、間違えても互いに通信できてしまう部分を jiyu が持つことになります。
鍵共有の連結の順序や、長さの検査がその部分です。
aws-lc-rs では、ハイブリッドの組み立ては rustls 自身が持ち、主要なブラウザとの相互接続で使われています。
ML-KEM の実装は、mlkem-native を取り込んだものです。
mlkem-native は、C を CBMC で、アセンブリを HOL Light で検証しています。

二つの暗号の実装を同時に入れることはしません ([設計の概要](../design/README.md))。
rustls は、プロセス全体の実装を一つに決められないと異常終了します。
また、C の暗号ライブラリを二つビルドすることにもなります。

代わりに払うものは、次のとおりです (Apple Silicon、release ビルドで測定)。

* バイナリは、15,315,664 バイトから 16,828,720 バイトへ、約 1.5 MB 増えます。
* ビルドは、aws-lc-sys の C をビルドする分、初回が長くなります。
* ライセンスは、aws-lc-sys が ISC、Apache-2.0、MIT、BSD-3-Clause の組み合わせで、`deny.toml` の許可の範囲に収まります。

aws-lc-rs も、ring と同じく対象向けに C をビルドします。
そのため、Linux のランナーから macOS 向けに型検査できるのは、これまでどおり `jiyu-platform` だけです。

## 帰結

X25519MLKEM768 を送るブラウザと jiyu の間の通信は、ハイブリッドの鍵交換で守られます。
古典的な側か ML-KEM の側の一方が破られても、もう一方が残ります。
ring 固有の API を使っていた箇所 (ダイジェスト、署名の検証) は、同じ形の aws-lc-rs の API に置き換えました。
