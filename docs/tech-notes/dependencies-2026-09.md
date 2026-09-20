# 依存の見直し（2026-09-20）

jiyu が引いている Rust の依存を数え、何が重いのかを測ったうえで、外せるものを外した記録である
対象は macOS の開発機（macOS 27、Apple Silicon）、release ビルドである

## 測り方

```sh
grep -c '^name = ' Cargo.lock                                      # 推移的も含めた総数
cargo tree -p jiyu --edges normal --prefix none | awk '{print $1}' | sort -u | wc -l   # バイナリが引く数
cargo tree -p <crate> --edges normal --prefix none | awk '{print $1}' | sort -u | wc -l # その依存が連れてくる数
```

## 最初の状態

`Cargo.lock` に 290、`jiyu` バイナリが引くのが 206 だった
直接の依存が連れてくる数は次のとおりである

- gix：97（うち `gix-` で始まるものが 43）
- axum：55
- objc2 系（objc2、foundation、app-kit、user-notifications、block2、dispatch2）：合わせて 9
- sysinfo：6
- listeners：2

重さの実態は想定と違った
「プロセスとソケットの見方が三重になっている」（listeners、sysinfo、libc）のは設計上の問題であって、依存の量としては 8 crate にすぎない
量で効くのは gix と axum の二つである

## gix を外した

gix を使っていたのは 2 か所だけだった

- `gix::discover(dir)`：worktree の根、共有の Git ディレクトリ、チェックアウト中のブランチ
- `origin` リモートの fetch URL：リポジトリ名の決定

同じファイルの `is_gone` は、名前を保持しているすべての対象について毎回走るため、もともと gix を使わずにファイルを直接読んでいた
残りも同じ読み方に揃えた

- worktree の根：`dir` から上へ `.git` を探す
- linked worktree：`.git` ファイルの `gitdir:` を辿り、`commondir` で共有のディレクトリへ戻る
- ブランチ：`HEAD` の `ref: refs/heads/<name>`。ハッシュなら detached とみなす
- リポジトリ名：`config` の `[remote "origin"]` の `url`

`config` は素朴な INI として読む
`include` や条件付き include の先にリモートを置いているリポジトリは「リモートなし」と読まれ、ディレクトリ名で命名される
gix は include を解決するため、ここだけは挙動が変わる。代わりの命名が常に存在するため、壊れる形にはならない

結果は次のとおりである

- `Cargo.lock`：290 → 193（−97）
- `jiyu` が引く crate：206 → 132（−74）
- release ビルドのバイナリ：12.5 MB → 11.1 MB（−1.4 MB）

検証は、実際の `git` コマンドで作ったリポジトリに対する 11 個のテストで行った
リモートなし、`origin` と別のリモートの併存、linked worktree（リポジトリの外と中の両方）、detached HEAD、bare リポジトリ、packed-refs のブランチ削除を含む

## axum を外した

制御 API（[ADR 0010](../adr/0010-control-api-uds.md)）は、Unix ドメインソケット上の 3 つの GET である
`/v1/status` と `/v1/servers` が JSON を返し、`/v1/events` が Server-Sent Events を流す
これを axum で書いていた

axum だけが連れてくるのは axum、axum-core、matchit、tower、tower-layer、sync_wrapper、mime、serde_path_to_error、percent-encoding である
tower-service だけは hyper-util と hyper-rustls も使うため残る

hyper は、プロキシのためにすでに直接の依存である
制御 API も hyper で書くと、接続の受け口が jiyu の中で一つになる

書き換えで自分の側に来たのは三つである

- 接続ごとの相手の uid の読み取り（`UnixStream::peer_cred`）と、自分以外の拒否
- 経路の振り分け（メソッドとパスの照合）
- Server-Sent Events の本体（`StreamBody` に broadcast の受信と 15 秒ごとのコメントを混ぜる）

停止の扱いを一つ変えた
axum の graceful shutdown は開いている接続の終了を待つが、`jiyu watch` はイベントの流れを開いたままにするため、待てば止まらない
接続を閉じて終わることにした。相手は同じ利用者の CLI であり、流れの終わりを見て知らせる

結果は次のとおりである

- `Cargo.lock`：193 → 184（−9）
- `jiyu` が引く crate：132 → 123（−9）

制御 API の結合テストは 8 件で、状態、一覧、イベントの受信、ソケットの権限、停止時の後始末に加えて、未知のパスが 404、GET 以外が 405 を返すことを確かめる
実機では、デーモンを入れ替えたうえで `jiyu doctor`、`jiyu ls`、`jiyu watch` を通し、新しい URL のイベントが `watch` に届くことを確認した

## 待ち受けの列挙を自前にした

`jiyu-platform` が OS に尋ねる入口は三つあった
待ち受けの列挙（listeners crate）、プロセスの所有者と作業ディレクトリとコマンドライン（sysinfo）、そして活動の手がかり（libc の `proc_listpids` と `proc_pidinfo`）である

調べたところ、三つとも `crates/jiyu-platform/src/listen.rs` の中だけで使われていた
境界はすでに 1 モジュールに閉じており、「三重化」で実際に困るのは次の二点だった

- ファイル記述子の走査が二重になる。手がかりを取るときに自分のユーザーのプロセスを歩き、列挙でまた全プロセスを歩く
- 名前の衝突。jiyu 自身にも `daemon::listeners` モジュールがあり、crate の `listeners` と紛らわしい

列挙を自前にした
`proc_listpids(PROC_UID_ONLY)` で自分のユーザーのプロセスを取り、`PROC_PIDLISTFDS` でソケットの記述子を取り、`PROC_PIDFDSOCKETINFO` で TCP かつ LISTEN のものを拾う
`sys/proc_info.h` の構造体を転写する必要があるが、`listeners` を macOS では dev-dependency として残し、同じソケットを別の方法で読む参照実装として突き合わせる
オフセットを誤れば、URL ではなくテストが落ちる

sysinfo は残した
argv と環境変数は `KERN_PROCARGS2` を自前で解く必要があり、jiyu が読むのは目印の 1 変数だけとはいえ、環境変数の全体を自分のメモリに載せることになる
依存 6 crate と引き換えにする理由が弱い

Linux は引き続き `listeners` crate を使う（`cfg(not(target_os = "macos"))` の依存）

結果は次のとおりである

- `Cargo.lock`：184 → 182（−2）
- 列挙の費用：3.0 ミリ秒 → 1.46 ミリ秒（全プロセスではなく自分のユーザーのプロセスだけを歩くため）
- 検知 1 周のアイドル時 CPU（`scale.rs`、release）：1 コアの 0.39% → 0.15%
- 検知の速さ：1.14 秒（変化なし）

## objc2 系は測ってから減らした

Apple のフレームワークの束縛は 6 つを直接引いていた
どれが本当に要るのかを、ほかの依存からも引かれているかどうかで調べた

- objc2、block2、objc2-encode：互いに引き合うため外せない
- objc2-foundation：app-kit と user-notifications が引くため外せない
- objc2-user-notifications：通知そのもの。[ADR 0019](../adr/0019-macos-app-bundle.md) の app bundle と対になる
- objc2-core-foundation：sysinfo も引くため、こちらの判断では消えない
- objc2-app-kit：jiyu だけが引く。`NSPasteboard` のためだけ
- dispatch2：jiyu だけが引く。`dispatch_main` のためだけ

外せるのは下の二つだけで、最大でも 2 crate である

**dispatch2 は外した**
使っていたのは `dispatch_main` の 1 関数で、これは libdispatch の C 関数であり、macOS のどのプロセスも libSystem 経由でリンクしている
`unsafe extern "C"` で 1 行宣言すれば足りる

**objc2-app-kit は残した**
`NSPasteboard` は通知をクリックしたときに URL をコピーするために使う
`pbcopy` を起動すれば crate は減るが、それは外部コマンドへの退避であり、AppKit はまさにこの仕事のための API である
1 crate と引き換えにする理由が弱い

検証は、デーモンを入れ替えて起動し、制御 API が応答することで行った
`dispatch_main` はデーモンのメインスレッドの入口であり（tokio は別スレッドで動く）、シンボルが解決しなければ起動しない
通知のクリックの経路そのものは変えていない

結果は `Cargo.lock` が 184 → 183（−1）である

## 最終的な数字

- `Cargo.lock`：290 → 183
- `jiyu` バイナリが引く crate：206 → 120
- release ビルドのバイナリ：12.5 MB → 10.6 MB
- 検知 1 周のアイドル時 CPU（`scale.rs`、release）：0.39% → 0.15%

残した依存はそれぞれ理由がある
sysinfo は、argv と環境変数を自前で読むと環境変数の全体を jiyu のメモリに載せることになるため
objc2 系は、通知が Apple のフレームワークでしか実現できないため
listeners は、Linux の列挙と、macOS での自前実装の突き合わせのため
