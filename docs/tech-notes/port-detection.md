# ポート検知とプロセス特定

## 非特権での列挙

macOS は sysctl の `net.inet.tcp.pcblist_n` 経由で全 LISTEN ソケットと PID を非 root で取れる（netstat がこの方式）
ただし fd や CWD の詳細は libproc 経由で自ユーザーのプロセスに限られる
Linux は `/proc/net/tcp` で全ポート、uid、inode が見えるが、inode から PID を引く fd スキャンは自ユーザーに限られ、他ユーザーはポートのみ可視で PID 不明になる
ローカル実機（macOS 26）で非 root の `netstat -anv -p tcp` が全 LISTEN に PID 列を表示し、`lsof` は自ユーザー分のみ返すことを確認した

- https://github.com/darlinghq/darling-network_cmds/blob/master/netstat.tproj/inet.c
- https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html

確度は確認できた
「自ユーザー所有プロセスのみ対象」という方針は非特権制約と一致する

## PID から CWD

macOS は `proc_pidinfo(PROC_PIDVNODEPATHINFO)`、Linux は `/proc/<pid>/cwd` の readlink で取る
いずれも自ユーザーのプロセスに限られる
libproc crate の `pidcwd` は macOS ビルドでは未実装エラーを返す実装のため、自前 FFI か sysinfo の `Process::cwd()` を使う

- https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h
- https://github.com/andrewdavidmackenzie/libproc-rs/blob/master/src/libproc/proc_pid.rs
- https://docs.rs/sysinfo/latest/sysinfo/struct.Process.html

確度は確認できた（libproc の未実装はソースの cfg 分岐、取得経路はローカル実機）

## crate 選定

列挙と PID とプロセス名の取得には listeners（0.6.1、2026-08 更新）が目的に合う
netstat2 はプロセス名を返さず、sysinfo はソケット非対応だが CWD 取得に使える
Git 情報は gix（gitoxide）が `main_repo()` や `common_dir()` を備え、linked worktree から main リポジトリを取れる
純 Rust 単一バイナリ方針では gix が git2（libgit2 バインディング）より適する

- https://github.com/GyulyVGC/listeners
- https://docs.rs/netstat2/latest/netstat2/
- https://docs.rs/gix/latest/gix/struct.Repository.html

crate の存在と API は確認できた
選定判断は推測（要件適合からの評価）

## HTTP 判定

生 TCP 接続だけでは HTTP と判別できない
接続後に相手が先に喋る server-first のプロトコル（SSH、MySQL、SMTP など）は受動観測で除外でき、沈黙するもの（PostgreSQL、Redis、HTTP 自身）はプローブが要る
Redis は HTTP らしき入力に `Possible SECURITY ATTACK detected` を記録して切断し、PostgreSQL も不正パケットをログに残す
このためプロセス名と既知ポートの denylist で先に除外し、受動バナー待ち、最後に沈黙したものだけへ HTTP プローブという三段構えが副作用最小になる

- https://nmap.org/book/vscan-technique.html
- https://github.com/redis/redis/issues/3807

プロトコル挙動は確認できた
三段構えは提案（推測）

## Docker とポーリング

Docker Desktop（macOS）の公開ポートはホスト側で `com.docker.backend`（ユーザー所有、非 root）が LISTEN する
検知対象に入るが CWD がプロジェクトと無関係なため URL の割り当てには使えない
コンテナ対応付けには Docker Engine API の併用が要る
非特権でのイベント駆動検知は macOS（EndpointSecurity は要エンタイトルメント）も Linux（eBPF は要 CAP_BPF、sock_diag に通知機構なし）も使えず、ポーリング一択になる
VS Code の自動フォワードは「スキャン所要時間の移動平均 × 20、下限 2 秒」の適応間隔を使う（`calculateDelay`）

- https://docs.docker.com/desktop/setup/install/mac-permission-requirements/
- https://github.com/microsoft/vscode/blob/main/src/vs/workbench/api/node/extHostTunnelService.ts
- https://developer.apple.com/documentation/endpointsecurity
- https://man7.org/linux/man-pages/man7/capabilities.7.html
- https://man7.org/linux/man-pages/man7/sock_diag.7.html

確度は確認できた

## 予約ポートの bind 挙動

ループバック（127.0.0.1 と ::1）を予約したうえで、後発プロセスが同じポートを取れるかをローカル実機（macOS 26.5.2）で実測した

`SO_REUSEADDR` を設定した後発プロセスは、`0.0.0.0` と v6only の `::` に限って bind に成功し、予約と同居する
dual-stack の `::` と 127.0.0.1 への bind は EADDRINUSE で失敗する
`SO_REUSEADDR` を設定しない場合は、いずれの宛先も EADDRINUSE で失敗する
予約側の `SO_REUSEADDR` の有無は結果を変えなかった
同居が成立した場合でも、127.0.0.1 および ::1 宛の接続はより限定的な bind を持つ予約側のリスナーが受け取ることを、接続と `select` で確認した
逆順（後発が `0.0.0.0` を先に取り、あとから 127.0.0.1 を予約）も成功する

Node.js は `net.Server` で既定的に `SO_REUSEADDR` を設定するため、`vite --host` のような全インターフェース公開の起動がこの同居に該当する
このとき開発サーバーは bind に成功したと認識するので、空きポートへの退避が起こらない

確度は確認できた（ローカル実機、macOS のみ）
Linux は BSD と挙動が異なりうるが、jiyu は同居を実行時に検知して扱うため、結果によって振る舞いは変わらない（[ADR 0008](../adr/0008-unified-origin.md)）
