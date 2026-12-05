# 依存の見直し（2026-09-20）

このノートは、jiyu が引いている Rust の依存を数え、何が重いのかを測定したうえで、外せるものを外した記録です。
対象は macOS の開発機 (macOS 27、Apple Silicon) での release ビルドです。

## 測り方

依存の数は、次のコマンドで数えました。

```sh
grep -c '^name = ' Cargo.lock                                      # 推移的も含めた総数
cargo tree -p jiyu --edges normal --prefix none | awk '{print $1}' | sort -u | wc -l   # バイナリが引く数
cargo tree -p <crate> --edges normal --prefix none | awk '{print $1}' | sort -u | wc -l # その依存が連れてくる数
```

## 最初の状態

最初は、`Cargo.lock` に 290 の crate があり、`jiyu` バイナリが引くのは 206 でした。
直接の依存が連れてくる数は、次のとおりです。

* gix: 97 (うち `gix-` で始まるものが 43)
* axum: 55
* objc2 系 (objc2、foundation、app-kit、user-notifications、block2、dispatch2): 合わせて 9
* sysinfo: 6
* listeners: 2

重さの実態は、想定と違いました。
プロセスとソケットの見方が listeners、sysinfo、libc の三重になっている点は設計上の問題で、依存の量としては 8 crate にすぎません。
量で効いているのは、gix と axum の二つです。

## gix を外した

gix を使用していたのは、次の 2 か所だけでした。

* `gix::discover(dir)`: worktree の根、共有の Git ディレクトリ、チェックアウト中のブランチ
* `origin` リモートの fetch URL: リポジトリ名の決定

同じファイルの `is_gone` は、名前を保持しているすべての対象について毎回実行されるため、もともと gix を使用せずにファイルを直接読んでいました。
残りの 2 か所も、次のように同じ読み方にそろえました。

* worktree の根は、`dir` から上へ `.git` を探します。
* linked worktree は、`.git` ファイルの `gitdir:` をたどり、`commondir` で共有のディレクトリへ戻ります。
* ブランチは、`HEAD` の `ref: refs/heads/<name>` から読みます。ハッシュであれば detached とみなします。
* リポジトリ名は、`config` の `[remote "origin"]` の `url` から読みます。

`config` は素朴な INI として読みます。
そのため、`include` や条件付き include の先にリモートを置いているリポジトリは「リモート無し」と読まれ、ディレクトリ名で命名されます。
gix は include を解決するため、この点だけは挙動が変わります。
ただし代わりの命名が常に存在するため、壊れる形にはなりません。

結果は次のとおりです。

* `Cargo.lock`: 290 → 193 (−97)
* `jiyu` が引く crate: 206 → 132 (−74)
* release ビルドのバイナリ: 12.5 MB → 11.1 MB (−1.4 MB)

検証は、実際の `git` コマンドで作成したリポジトリに対する 11 個のテストで行いました。
テストは、リモート無し、`origin` と別のリモートの併存、linked worktree (リポジトリの外と中の両方)、detached HEAD、bare リポジトリ、packed-refs のブランチ削除を含みます。

## axum を外した

制御 API ([ADR 0010](../adr/0010-control-api-uds.md)) は、Unix ドメインソケット上の 3 つの GET です。
`/v1/status` と `/v1/servers` が JSON を返し、`/v1/events` が Server-Sent Events を流します。
これまでは、これを axum で記述していました。

axum だけが連れてくるのは、axum、axum-core、matchit、tower、tower-layer、sync_wrapper、mime、serde_path_to_error、percent-encoding です。
tower-service だけは hyper-util と hyper-rustls も使用するため、残ります。

hyper は、プロキシのためにすでに直接の依存になっています。
制御 API も hyper で記述すると、jiyu の中で接続の受け口が一つになります。

書き換えによって、次の三つを jiyu の側で実装することになりました。

* 接続ごとの相手の uid の読み取り (`UnixStream::peer_cred`) と、自分以外の拒否
* 経路の振り分け (メソッドとパスの照合)
* Server-Sent Events の本体 (`StreamBody` に broadcast の受信と 15 秒ごとのコメントを混ぜる)

停止の扱いを一つ変えました。
axum の graceful shutdown は、開いている接続の終了を待ちます。
`jiyu watch` はイベントの流れを開いたままにするため、終了を待つとデーモンが止まりません。
そこで、接続を閉じて終了することにしました。
相手は同じ利用者の CLI で、流れの終わりを見て利用者に知らせます。

結果は次のとおりです。

* `Cargo.lock`: 193 → 184 (−9)
* `jiyu` が引く crate: 132 → 123 (−9)

制御 API の結合テストは 8 件です。
状態、一覧、イベントの受信、ソケットの権限、停止時の後始末に加えて、未知のパスが 404 を、GET 以外が 405 を返すことを確かめます。
実機では、デーモンを入れ替えたうえで `jiyu doctor`、`jiyu ls`、`jiyu watch` を実行し、新しい URL のイベントが `watch` に届くことを確認しました。

## 待ち受けの列挙を自前にした

`jiyu-platform` が OS に問い合わせる入口は、三つありました。

* 待ち受けの列挙 (listeners crate)
* プロセスの所有者と作業ディレクトリとコマンドライン (sysinfo)
* 活動の手がかり (libc の `proc_listpids` と `proc_pidinfo`)

調べたところ、三つとも `crates/jiyu-platform/src/listen.rs` の中だけで使用されていました。
境界はすでに 1 つのモジュールに閉じており、三重化で実際に困るのは次の二点でした。

* ファイル記述子の走査が二重になります。手がかりを取得するときに自分のユーザーのプロセスを歩き、列挙でまた全プロセスを歩きます。
* 名前が衝突します。jiyu 自身にも `daemon::listeners` モジュールがあり、crate の `listeners` と紛らわしくなっています。

そこで、列挙を自前で実装しました。
`proc_listpids(PROC_UID_ONLY)` で自分のユーザーのプロセスを取得し、`PROC_PIDLISTFDS` でソケットの記述子を取得し、`PROC_PIDFDSOCKETINFO` で TCP かつ LISTEN のものを拾います。
この実装には、`sys/proc_info.h` の構造体を転写する必要があります。
そのため、`listeners` を macOS では dev-dependency として残し、同じソケットを別の方法で読む参照実装として結果を突き合わせます。
オフセットを誤れば、URL ではなくテストが失敗します。

sysinfo は残しました。
argv と環境変数を自前で読むには、`KERN_PROCARGS2` を解析する必要があります。
jiyu が読むのは目印の 1 変数だけですが、自前で読むと環境変数の全体を自分のメモリに載せることになります。
依存の 6 crate と引き換えにするには、理由が弱いと判断しました。

Linux では、引き続き `listeners` crate を使用します (`cfg(not(target_os = "macos"))` の依存)。

結果は次のとおりです。

* `Cargo.lock`: 184 → 182 (−2)
* 列挙の費用: 3.0 ミリ秒 → 1.46 ミリ秒 (全プロセスではなく自分のユーザーのプロセスだけを歩くため)
* 検知 1 周のアイドル時 CPU (`scale.rs`、release): 1 コアの 0.39% → 0.15%
* 検知の速さ: 1.14 秒 (変化なし)

## objc2 系は測ってから減らした

jiyu は、Apple のフレームワークの束縛を 6 つ直接引いていました。
どれが本当に必要かを、ほかの依存からも引かれているかどうかで調べました。

* objc2、block2、objc2-encode は、互いに引き合うため外せません。
* objc2-foundation は、app-kit と user-notifications が引くため外せません。
* objc2-user-notifications は、通知そのものです。[ADR 0019](../adr/0019-macos-app-bundle.md) の app bundle と対になります。
* objc2-core-foundation は、sysinfo も引くため、jiyu の判断では消えません。
* objc2-app-kit は、jiyu だけが引いています。用途は `NSPasteboard` だけです。
* dispatch2 は、jiyu だけが引いています。用途は `dispatch_main` だけです。

外せるのは最後の二つだけで、最大でも 2 crate です。

dispatch2 は外しました。
使用していたのは `dispatch_main` の 1 関数だけです。
これは libdispatch の C 関数で、macOS のどのプロセスも libSystem 経由でリンクしています。
そのため、`unsafe extern "C"` で 1 行宣言すれば足ります。

objc2-app-kit は残しました。
`NSPasteboard` は、通知をクリックしたときに URL をコピーするために使用します。
`pbcopy` を起動すれば crate は減りますが、それは外部コマンドへの退避です。
AppKit はまさにこの仕事のための API であり、1 crate と引き換えにするには理由が弱いと判断しました。

検証は、デーモンを入れ替えて起動し、制御 API が応答することで行いました。
`dispatch_main` はデーモンのメインスレッドの入口であり (tokio は別のスレッドで動きます)、シンボルが解決しなければデーモンは起動しません。
通知のクリックの経路そのものは変えていません。

結果として、`Cargo.lock` は 184 → 183 (−1) になりました。

## 最終的な数字

* `Cargo.lock`: 290 → 183
* `jiyu` バイナリが引く crate: 206 → 120
* release ビルドのバイナリ: 12.5 MB → 10.6 MB
* 検知 1 周のアイドル時 CPU (`scale.rs`、release): 0.39% → 0.15%

残した依存には、それぞれ理由があります。

* sysinfo は、argv と環境変数を自前で読むと、環境変数の全体を jiyu のメモリに載せることになるためです。
* objc2 系は、通知が Apple のフレームワークでしか実現できないためです。
* listeners は、Linux での列挙と、macOS での自前実装の突き合わせに使用するためです。
