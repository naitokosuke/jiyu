# 設定ファイルと crate

serde_yaml は 2024-03 にアーカイブされ、後継の serde_yml は RUSTSEC-2025-0068 で unsound かつ unmaintained と勧告された
代替は serde_norway（drop-in 重視）または serde-saphyr（新規実装、安全性重視）である
設定ディレクトリは etcetera の XDG strategy が「ユーザーが編集する CLI ツールは macOS でも XDG を推奨」と明記しており、これに従う

- https://rustsec.org/advisories/RUSTSEC-2025-0068.html
- https://docs.rs/etcetera

確度は確認できた
