# ポート検知とプロセス特定

## 非特権での列挙

macOS では、sysctl の `net.inet.tcp.pcblist_n` を通して、すべての LISTEN ソケットと PID を root 無しで取得できます。
netstat もこの方式を使用しています。
ただし、fd や CWD の詳細を libproc 経由で取得できるのは、自ユーザーのプロセスに限られます。
ローカル実機 (macOS 26) で、非 root の `netstat -anv -p tcp` がすべての LISTEN に PID 列を表示し、`lsof` は自ユーザーの分だけを返すことを確認しました。

Linux では、`/proc/net/tcp` ですべてのポート、uid、inode を参照できます。
inode から PID を引く fd のスキャンは、自ユーザーのプロセスに限られます。
そのため他のユーザーのソケットは、ポートだけが見え、PID は分かりません。

* https://github.com/darlinghq/darling-network_cmds/blob/master/netstat.tproj/inet.c
* https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html

確度は「確認できた」です。
「自ユーザーが所有するプロセスだけを対象にする」という方針は、この非特権の制約と一致します。

## PID から CWD

PID から CWD を取得するには、macOS では `proc_pidinfo(PROC_PIDVNODEPATHINFO)` を、Linux では `/proc/<pid>/cwd` の readlink を使用します。
いずれも自ユーザーのプロセスに限られます。
libproc crate の `pidcwd` は macOS のビルドでは未実装のエラーを返すため、自前の FFI か sysinfo の `Process::cwd()` を使用します。

* https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h
* https://github.com/andrewdavidmackenzie/libproc-rs/blob/master/src/libproc/proc_pid.rs
* https://docs.rs/sysinfo/latest/sysinfo/struct.Process.html

確度は「確認できた」です。
libproc の未実装はソースの cfg の分岐で、取得の経路はローカル実機で確認しました。

## crate 選定

ソケットの列挙と、PID とプロセス名の取得には、listeners (0.6.1、2026-08 更新) が目的に合います。
netstat2 はプロセス名を返しません。
sysinfo はソケットに対応していませんが、CWD の取得に使用できます。

Git の情報は、gix (gitoxide) で取得します。
gix は `main_repo()` や `common_dir()` を備えており、linked worktree から main リポジトリを取得できます。
純粋な Rust の単一バイナリという方針には、git2 (libgit2 のバインディング) より gix が適しています。

* https://github.com/GyulyVGC/listeners
* https://docs.rs/netstat2/latest/netstat2/
* https://docs.rs/gix/latest/gix/struct.Repository.html

crate の存在と API は「確認できた」です。
選定の判断は、要件への適合から評価した「推測」です。

## HTTP 判定

TCP で接続しただけでは、相手が HTTP サーバーかを判別できません。
接続後に相手が先に送信する server-first のプロトコル (SSH、MySQL、SMTP など) は、受動的な観測で除外できます。
沈黙するプロトコル (PostgreSQL、Redis、HTTP 自身) を判別するには、プローブが必要です。

ただし、プローブには副作用があります。
Redis は HTTP らしき入力に `Possible SECURITY ATTACK detected` を記録して切断し、PostgreSQL も不正なパケットをログに残します。
そのため、次の三段構えにすると副作用が最小になります。

* プロセス名と既知のポートの denylist で、先に除外します。
* 受動的にバナーを待ちます。
* 最後に、沈黙したものだけに HTTP のプローブを送ります。

プロトコルの挙動は「確認できた」です。
三段構えは提案で、「推測」です。

* https://nmap.org/book/vscan-technique.html
* https://github.com/redis/redis/issues/3807

## Docker とポーリング

Docker Desktop (macOS) の公開ポートは、ホスト側で `com.docker.backend` (ユーザー所有、非 root) が LISTEN します。
このポートは検知の対象に入りますが、CWD がプロジェクトと無関係なため、URL の割り当てには使用できません。
コンテナと対応付けるには、Docker Engine API を併用する必要があります。

非特権のままイベント駆動で検知する手段は、macOS にも Linux にもありません。
macOS の EndpointSecurity はエンタイトルメントが必要です。
Linux の eBPF は CAP_BPF が必要で、sock_diag には通知の機構がありません。
そのため、検知はポーリング一択になります。
VS Code の自動フォワードは、「スキャンの所要時間の移動平均 × 20、下限 2 秒」という適応的な間隔を使用しています (`calculateDelay`)。

* https://docs.docker.com/desktop/setup/install/mac-permission-requirements/
* https://github.com/microsoft/vscode/blob/main/src/vs/workbench/api/node/extHostTunnelService.ts
* https://developer.apple.com/documentation/endpointsecurity
* https://man7.org/linux/man-pages/man7/capabilities.7.html
* https://man7.org/linux/man-pages/man7/sock_diag.7.html

確度は「確認できた」です。

## 予約ポートの bind 挙動

ループバック (127.0.0.1 と ::1) のポートを予約したうえで、後発のプロセスが同じポートを取得できるかを、ローカル実機 (macOS 26.5.2) で実測しました。

`SO_REUSEADDR` を設定した後発のプロセスは、`0.0.0.0` と v6only の `::` に限って bind に成功し、予約と同居します。
dual-stack の `::` と 127.0.0.1 への bind は、EADDRINUSE で失敗します。
`SO_REUSEADDR` を設定しない場合は、いずれの宛先も EADDRINUSE で失敗します。
予約側の `SO_REUSEADDR` の有無は、結果を変えませんでした。
逆の順序 (後発が `0.0.0.0` を先に取得し、あとから 127.0.0.1 を予約) も成功します。

同居が成立した場合でも、127.0.0.1 と ::1 宛の接続は、より限定的な bind を持つ予約側のリスナーが受け取ります。
この点は、実際に接続して `select` で確認しました。

Node.js の `net.Server` は既定で `SO_REUSEADDR` を設定するため、`vite --host` のように全インターフェースに公開する起動がこの同居に該当します。
このとき開発サーバーは bind に成功したと認識するため、空いているポートへの退避が起こりません。

確度は「確認できた」(ローカル実機、macOS のみ) です。
Linux は BSD と挙動が異なる可能性があります。
ただし jiyu は同居を実行時に検知して扱うため、その結果によって jiyu の振る舞いは変わりません ([ADR 0008](../adr/0008-unified-origin.md))。
