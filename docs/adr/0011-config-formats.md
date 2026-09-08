# 設定ファイルの形式に TOML と JSON を採る

## 状態

採用

## 文脈

グローバルとプロジェクトの二層の設定を、人が直接編集する
形式の選択は、単一バイナリで外部依存を持たないという配布方針に直結する

## 決定

TOML と JSON をサポートする
YAML は要望に応じて追加しうる
PKL は対象外とする

設定ディレクトリは etcetera の XDG strategy に従う

## 根拠

TOML と JSON はいずれも純 Rust のパーサーで読め、単一バイナリの方針を崩さない

PKL は評価に外部ランタイムを要し、外部依存の事前インストールを要さないという方針と両立しない

YAML を足す場合の crate 選定には注意が要る
serde_yaml は 2024-03 にアーカイブされ、後継の serde_yml は RUSTSEC-2025-0068 で unsound かつ unmaintained と勧告された
候補は serde_norway か serde-saphyr になる

etcetera は、ユーザーが編集する CLI ツールの設定は macOS でも XDG に従うのがよいと明記している

## 帰結

同一スコープに複数の形式のファイルが並びうるため、探索順で最初の 1 ファイルのみ採用し、残りは警告する

## 参照

[設定ファイルと crate](../tech-notes/config-files.md)
