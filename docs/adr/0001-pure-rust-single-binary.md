# 純 Rust の単一バイナリで実装する

## 状態

採用

## 文脈

jiyu の対象は開発者のローカル環境で、導入の手間がそのまま採用の障壁になります。
ランタイムやパッケージマネージャーの事前インストールを求めると、利用者は初回の導入で脱落します。

その一方で、jiyu は OS 固有の API に触れる処理を抱えています。
信頼ストアの操作、LISTEN ソケットの列挙、プロセスの作業ディレクトリの取得がそれにあたります。

## 決定

純 Rust で実装し、単一の実行可能バイナリとして配布します。
外部依存の事前インストールは前提にしません。

OS との接点のうち、次のものだけは OS に標準で入っているコマンドへ委譲します。

* 信頼ストアへの登録 (macOS の `security`、Linux のディストリごとの更新コマンドと `certutil`)
* 通知用の app bundle の署名 (macOS の `codesign`、[ADR 0019](0019-macos-app-bundle.md))
* ブラウザで URL を開くこと (macOS の `open`、Linux の `xdg-open`)

`jiyu browser` は、利用者の手元にある Chrome とその派生を起動します ([ADR 0013](0013-browser-scoped-proxy-intercept.md)、[ADR 0039](0039-chromium-profile-for-interception.md))。

Git 情報は、libgit2 のバインディングの git2 も純 Rust の gix も使わず、`.git` の中のファイルを直接読みます ([依存の見直し](../tech-notes/dependencies-2026-09.md))。

## 帰結

Linux で Firefox と Chromium のプロファイルへ登録する `certutil` は、標準では導入されていないことがあります。
その場合、jiyu は手動信頼へ縮退します。
cert9.db を直接書き込める Rust crate が見つからないため、この外部コマンドへの依存は避けられません。

## 参照

[証明書と信頼ストア](../tech-notes/certificates.md)、[ポート検知とプロセス特定](../tech-notes/port-detection.md)
