# `jiyu` 技術ノート

技術ノートは、[requirements.md](../requirements.md) の各要件を裏付ける調査結果を、領域ごとに 1 ファイルへ分けてまとめたものです。
調査は 2026-08-20 から 2026-09-27 にかけて実施し、記載はそれぞれの調査の時点の状況に基づいています。
各ノートは確度を、「確認できた」(一次情報またはローカル実機で確認) と「推測」に区別して示します。

## 目次

* [名前解決](name-resolution.md)
* [証明書と信頼ストア](certificates.md)
* [ポート検知とプロセス特定](port-detection.md)
* [標準ポート 80 / 443](privileged-ports.md)
* [デーモン常駐](daemon.md)
* [SSR ランタイムの CA 環境変数](ssr-ca-env.md)
* [デスクトップ通知](desktop-notifications.md)
* [OS の API とコマンドの使い方](os-interfaces.md)
* [設定ファイルと crate](config-files.md)
* [競合と差別化](prior-art.md)
* [競合の実装](competitor-implementations.md)
* [実装時に確認する事項](implementation-checks.md)
* [実機検証の記録（2026-09-19）](verification-2026-09.md)
* [実機検証の記録 (2026-12-31)](verification-2026-12.md)
* [資源の使用量の計測（2026-09-20）](performance-2026-09.md)
* [プロファイルの見直し（2026-12-22）](performance-2026-12.md)
* [依存の見直し（2026-09-20）](dependencies-2026-09.md)
* [検証の道具の試行（2026-09-25〜27）](verification-tools-2026-09.md)
