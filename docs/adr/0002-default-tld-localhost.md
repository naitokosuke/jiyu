# 既定 TLD に `.localhost` を使う

## 状態

採用

## 文脈

割り当てる URL の TLD を選ぶ
候補は `.localhost`、`.test`、`.local`、実在 TLD である

## 決定

既定を `.localhost` とする
差し替えるオプションは用意するが、既定は変えない

## 根拠

RFC 6761 がサブドメイン込みの loopback 解決を規定しており、Chrome と Firefox は任意の深さの `*.localhost` をハードコードで解決し、HTTP でも secure context として扱う

`.test` はブラウザ内蔵解決の対象外で、すべてのクライアントに DNS 設定が要り、secure context にもならない
`.local` は mDNS の予約と衝突する
実在 TLD は使わない
ローカル開発プロキシの hotel は、既定にしていた `.dev` が Google の gTLD になり、Chrome の名前衝突エラーで既存 URL が壊れた

## 帰結

同一ネットワークへの公開では `<branch>-<repo>.local` のような名前を mDNS のホスト名として広告するが、これは割り当てる URL の TLD とは別の用途である（[ADR 0012](0012-lan-mdns.md)）

差し替えるオプションはグローバル設定の `tld` として実装し、受け付ける値と差し替えが効く時点は [ADR 0032](0032-switching-the-tld.md) で決めた

## 参照

[名前解決](../tech-notes/name-resolution.md)
