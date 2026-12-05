# 設定ファイルと crate

YAML の読み込みには、serde_yaml とその後継の serde_yml のどちらも使用できません。
serde_yaml は 2024-03 にアーカイブされました。
後継の serde_yml は、RUSTSEC-2025-0068 で unsound かつ unmaintained と勧告されました。
代替は、drop-in を重視する serde_norway か、安全性を重視した新規実装の serde-saphyr です。

設定ディレクトリは、etcetera の XDG strategy の記述に従います。
etcetera は、ユーザーが編集する CLI ツールには macOS でも XDG を推奨すると明記しています。

* https://rustsec.org/advisories/RUSTSEC-2025-0068.html
* https://docs.rs/etcetera

確度は「確認できた」です。
