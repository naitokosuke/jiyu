# 既定 TLD に `.localhost` を使う

## 状態

採用

## 文脈

割り当てる URL の TLD を選択する必要があります。
候補は `.localhost`、`.test`、`.local`、実在 TLD です。

## 決定

既定の TLD を `.localhost` とします。
差し替えるオプションは用意しますが、既定は変えません。

## 根拠

RFC 6761 は、サブドメインを含めた loopback への解決を規定しています。
Chrome と Firefox は任意の深さの `*.localhost` をハードコードで解決し、HTTP でも secure context として扱います。

ほかの候補には、それぞれ次の問題があります。
`.test` はブラウザ内蔵の解決の対象外で、すべてのクライアントに DNS の設定が必要になり、secure context にもなりません。
`.local` は mDNS の予約と衝突します。
実在 TLD は使用しません。
ローカル開発プロキシの hotel では、既定にしていた `.dev` が Google の gTLD になり、Chrome の名前衝突エラーで既存の URL が壊れました。

## 帰結

同一ネットワークへの公開では、`<branch>-<repo>.local` のような名前を mDNS のホスト名として広告します ([ADR 0012](0012-lan-mdns.md))。
これは割り当てる URL の TLD とは別の用途です。

差し替えるオプションは、グローバル設定の `tld` として実装しました。
受け付ける値と差し替えが効く時点は、[ADR 0032](0032-switching-the-tld.md) で決めています。

## 参照

[名前解決](../tech-notes/name-resolution.md)
