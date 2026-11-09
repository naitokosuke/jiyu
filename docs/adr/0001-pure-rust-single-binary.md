# 純 Rust の単一バイナリで実装する

## 状態

採用

## 文脈

対象は開発者のローカル環境であり、導入の手間がそのまま採用の障壁になる
ランタイムやパッケージマネージャーの事前インストールを求めると、初回の導入で脱落する

一方で、信頼ストアの操作、LISTEN ソケットの列挙、プロセスの作業ディレクトリの取得は、いずれも OS 固有の API に触れる

## 決定

純 Rust で実装し、単一の実行可能バイナリとして配布する
外部依存の事前インストールを前提にしない

OS との接点のうち、次のものだけは OS に標準で入っているコマンドへ委譲する

- 信頼ストアへの登録（macOS の `security`、Linux のディストリごとの更新コマンドと `certutil`）
- 通知用の app bundle の署名（macOS の `codesign`、[ADR 0019](0019-macos-app-bundle.md)）
- ブラウザで URL を開くこと（macOS の `open`、Linux の `xdg-open`）

`jiyu browser` は、利用者の手元にある Chrome とその派生を起動する（[ADR 0013](0013-browser-scoped-proxy-intercept.md)、[ADR 0039](0039-chromium-profile-for-interception.md)）

Git 情報の取得には、libgit2 バインディングの git2 ではなく純 Rust の gix を使う

## 帰結

Linux で Firefox と Chromium のプロファイルへ登録する `certutil` は標準では未導入のことがあり、その場合は手動信頼へ縮退する
cert9.db を直接書ける Rust crate が見つからないため、この外部コマンド依存は避けられない

## 参照

[証明書と信頼ストア](../tech-notes/certificates.md)、[ポート検知とプロセス特定](../tech-notes/port-detection.md)
