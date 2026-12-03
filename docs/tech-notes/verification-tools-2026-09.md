# 検証の道具の試行（2026-09-25〜27）

[設計の外枠](../design/README.md#検証の方針)が定める道具のうち、Kani と cargo-mutants をこのリポジトリで実際に動かした記録である
確度はいずれも「確認できた」で、断りのないものはローカル実機（macOS 27.0 の Apple Silicon、`nix develop` の中）、CI と書いたものは GitHub Actions の runner である

## Kani

### 入れ方

Kani は nixpkgs に無い
`cargo install --locked kani-verifier` で `cargo-kani` 0.68.0 が `.cargo-home/bin` に入り、`cargo kani setup` が Kani 専用の Rust（nightly-2026-08-21）と CBMC 6.11.0 を `$KANI_HOME` に取ってくる
`$KANI_HOME` の既定は `~/.kani` で、開発シェルはこれをチェックアウトの中の `.kani-home` に向ける
`cargo kani` は自分の Rust を `RUSTUP_TOOLCHAIN` で指すため、`rust-toolchain.toml` の固定とは干渉しない

CBMC は C の実行時ライブラリの前処理に `gcc` という名前の道具を要求する
この Mac には Xcode Command Line Tools が無く、`/usr/bin/gcc` はそれを探して失敗する shim である
開発シェルは nix の clang を `gcc` の名前で置き、CBMC はそれで動く（`flake.nix`）

### 証明の形と所要時間

`crates/jiyu-core/src/label.rs` のラベルの正規化に harness を 3 本置いた
所要時間は、`cargo kani -p jiyu-core --harness <名前>` のコンパイルを含めた壁時計の時間である

- `normalize_yields_a_label`：任意の 8 バイト列（UTF-8 として正しいかを問わない）を正規化した結果が、空でなければ DNS ラベルの規則を満たす。9 秒
- `normalize_cuts_at_the_limit`：62 バイトの `a` に任意の 4 バイトを続けた入力で、63 バイトの切り詰めを越えても規則を満たす。101 秒
- `with_suffix_fits_and_keeps_the_suffix`：59 バイトの `a` に `a` か `-` を最大 4 バイト続けたラベルに、1000 未満の連番を付けても 63 バイトに収まり、連番が落ちず、連番の前にハイフンが二つ並ばない。16 秒。連番を任意の `u32` にすると 677 秒で、それでも成立した

### 書き換え前は終わらなかった

最初の harness は、`String` と `char` の上で動く元の `normalize` に、`from_utf8` で作った 8 バイトの `&str` を渡していた
これは 80 分たっても終わらなかった
記号的なバイト列の UTF-8 検証と `char` の復号、`String::push` のヒープの伸長が、CBMC の式を反復のたびに直列に膨らませる

そこで `normalize` を、63 バイトの固定配列の上でバイトを処理する関数に書き換えた
非 ASCII の文字は全バイトがハイフンになり、連続するハイフンは一つに潰れるので、結果は文字単位の処理と同じである
公開の関数の型は変えず、単体テストはそのまま通る
同じ性質の harness が 9 秒で終わった

66 バイトすべてを記号にした切り詰めの harness も 45 分で止めた
記号的な添字への書き込みが 66 回直列に並ぶためである
切り詰めの手前を固定の `a` で埋め、境界をまたぐ 4 バイトだけを記号にすると 101 秒で終わった

この二つが、[設計の外枠](../design/README.md#確かめ方)の「証明する層のコードは Kani が扱える形に書く」の根拠である

### CI

`.github/workflows/kani.yml` が、harness を持つ `label.rs` と `table.rs` に触れる PR と週 1 回の定期実行で `cargo kani -p jiyu-core` を回す
Linux の runner には gcc があるため、開発シェルの細工は要らない
初回の実行は、Kani の導入を含めて 3 分 36 秒だった

## cargo-mutants

nixpkgs の `cargo-mutants` 27.1.0 を開発シェルに入れた
`cargo mutants -p jiyu-core -j 2` は 326 の変異を 6 分で試し、209 を捕まえ（caught）、70 を見逃し（missed）、46 は compile できず（unviable）、1 が時間切れだった

見逃した 70 のうち 46 は `label.rs` の Kani の harness の中にある
harness は `cargo kani` だけが compile し、`cargo test` はそれを見ないため、harness の変異はすべて見逃しになる
`.cargo/mutants.toml` で `verification::` を対象から外し、harness の強さは別に確かめた
`normalize_into` の先頭のハイフンを落とす条件を壊すと、`normalize_yields_a_label` は 9 秒で `FAILED` を返す

残る 24 の見逃しのうち、名前表の約束に関わるものは次のとおりである

- `Table::unique` の連番の計算で `+` を `*` に変えても、テストは通る（`table.rs:396`）
- `Table::release` の比較を `!=` から `==` に変えても、テストは通る（`table.rs:354`）
- `Registry::drop_unused` と `Registry::free_rows` の条件の `&&` を `||` に変えても、テストは通る（`registry.rs:315`、`registry.rs:463`）

いずれも、行としては実行されているが結果を検査していない箇所であり、名前表を性質のテストと Kani に置き換える根拠になる
残りは `is_empty` のような小さなアクセサと、`health.rs` の `declined` の周りである

時間切れの 1 つは `trim_hyphens` の `len -= 1` を `len /= 1` に変えたもので、無限ループになる
テストは止まらず、cargo-mutants の時間切れが捕まえた

`.github/workflows/mutants.yml` が、PR では `--in-diff` で差分に触れる変異だけを `jiyu-core` 自身のテストで試し、見逃した変異をワークスペース全体のテストで試し直す
crate 全体は週 1 回の定期実行で、その週に `jiyu-core` が変わったときだけ回す

## 名前表の証明と性質テスト

名前表を、場所、基底名、コマンドの型引数と、固定長の配列（既定 500 行）で総称化した
デーモンはパスとラベルと文字列を、証明は 1 バイトの整数を渡し、同じコードを動かす
基底名には `release-2` と `release` の連番 2 が同じ名前になる写像を使い、名前の衝突を基底名ではなく名前で見ることを証明の中でも要求した

### 証明の形と所要時間

harness は帰納的である
不変条件を満たす任意の 3 行の表を `kani::any()` で取り、一つの操作を加え、不変条件と操作ごとの事後条件を `assert!` で述べる
行が記録するプロセスは、証明のときだけ 2 個にした（本番は 8 個）
所要時間は開発機での壁時計の時間である

- `stop_keeps_the_invariant`：183 秒、5.2 GB
- `release_keeps_the_invariant`：226 秒、5.8 GB
- `forget_ended_keeps_the_invariant`：279 秒、6.0 GB
- `stop_all_keeps_the_invariant`：1513 秒、5.1 GB
- `rekey_keeps_the_invariant_and_the_name`：151 秒
- `reclaim_keeps_the_invariant_and_takes_only_what_matches`：202 秒、5.1 GB
- `assign_keeps_the_invariant`：310 秒、5.4 GB
- `reserve_keeps_the_invariant`：281 秒

stop、release、forget、stop_all は最初は一つの harness が四つの操作から選ぶ形だったが、それは 7.0 GB を使って runner に切られた
一つずつに分けると、どれも 6 GB に収まる
`stop_all` だけは、全部の行に触る操作であるためか、他の 5 倍から 8 倍の時間がかかる

CI は harness を一つずつ、または二つずつのジョブに分けて並べて回す
runner では手元の 2 倍から 3 倍の時間がかかり、一つのジョブに二つ以上入れると 30 分の上限を越えることがあった

### ソルバーとメモリ

非公開リポジトリの標準の runner は 2 コア 7 GB で、Kani の既定のソルバー cadical はこの証明に 7.2 GB を使い、runner に切られた
`assign_keeps_the_invariant` を開発機で三つのソルバーで測った結果は次のとおりで、名前表の harness には `#[kani::solver(minisat)]` を付けた

- minisat：310 秒、最大 5.4 GB
- cadical：282 秒、最大 7.2 GB
- kissat：843 秒、最大 5.9 GB

### 終わらなかった形

最初の形は、8 個のプロセスを記録する行で 10 分、2 個にしても 30 分たっても最初の harness が終わらなかった
重かったのは不変条件の検査で、行を `Vec` に集めてから比べていた
集める数が記号的なので、CBMC は長さが記号的なヒープの割り当てを展開する
配列の上で直接比べる形に書き換えると、同じ harness が 7 分で終わった
`reclaim` も回収した行を `Vec` に集めて返すため 15 分で打ち切りになり、行を一つずつ受け取る内部の関数を切り出して、証明はそれを数えるだけにした

### 書いた性質の方が間違っていた二件

性質のテストが、[ADR 0017](../adr/0017-url-naming.md) に書いた「同じ場所の行は同じ基底名を持つ」を 3 手で反証した
`jiyu run` に約束した名前は、その開発サーバーが待ち受けた場所へ行ごと移るので、打ったディレクトリの下で待ち受けたときに、その場所の他の行と基底名が違う
これは [ADR 0027](../adr/0027-run-tells-the-assigned-name.md) が決めたとおりの振る舞いであり、不変条件から外した

Kani が、「予約は既存の名前を奪わない」の harness を反証した
表が満杯のとき、予約は最後に使われたのが最も古い停止中の行を回収してから名前を選ぶ
回収した行の名前は空いているので、予約がそれを取ることがある
性質は「回収した行を除いて」奪わない、が正しく、harness をそう直した

### 性質のテスト

`crates/jiyu-core/tests/name_table.rs` が、実際の型（パス、ラベル、コマンド行）で名前表とレジストリの操作列を生成し、各歩で不変条件と事後条件を確かめる
レジストリの列には、デーモンの再起動（永続化した行から表を作り直し、稼働中の全サーバーを別のブランチの上で観測し直す）を含め、名前が変わらず通知が出ないことを確かめる
256 ケースで 1 秒、4096 ケースで 14 秒である

### 変異の比較

総称化と性質テストの後で `cargo mutants -p jiyu-core -j 2` を回すと、313 の変異を 6 分で試し、230 を捕まえ、30 を見逃し、52 は compile できず、1 が時間切れだった
前回見逃した `Table::release` の比較、`Registry::free_rows` の二つの条件は、性質テストが捕まえるようになった
`Table::unique` の候補の数は `N + 1` から `N` に改めた
名前を選ぶ前に行を一つ空けているので、候補は `N` で足り、`+` を `*` に変えた変異は結果の変わらない変異だった

新しく見逃したのは、`from_records` が上限を超えた記録を落とす条件と、`invariant` と `each_once` を常に真に変えたものである
どちらも検査が「真である」ことしか確かめていなかったためで、上限を超えた読み込みと、偽になる表を作る単体テストを足した
残る見逃しは `is_empty` のようなアクセサ、`Full` の表示、`health.rs` の `declined` の周りで、名前表の約束には関わらない

## miri

### 入れ方

miri は nightly にしか付かない
固定した 1.98.1 を覆い隠さないよう、開発シェルとは別に `nix develop .#miri` を足した（`flake.nix`）
rust-overlay の最新の nightly（1.100.0-nightly、2026-09-19）に `miri` と `rust-src` を足したものである
`cargo miri setup` が sysroot を 21 秒で作り、`~/Library/Caches/org.rust-lang.miri` に置く

`unsafe` があるのは `jiyu-platform` だけで、ほかは `crates/jiyu/tests/detection.rs` のテストの側に一つあるだけである

### 隔離と外部関数

`nix develop .#miri -c cargo miri test -p jiyu-platform` は、隔離が有効なままだと `tempfile` の `mkdir` で止まる
記事の言うとおり `MIRIFLAGS=-Zmiri-disable-isolation` が要る

それを付けても、最初に外部関数を踏んだテストで打ち切りになる
テストを一つずつ走らせて数えると、51 本のうち 35 本が通り、16 本が「呼べない外部関数」で止まった
内訳は `posix_spawnattr_init` が 5 本、`proc_pidinfo` が 3 本、`proc_listpids` と `mach_host_self` と `fclonefileat` が 2 本ずつ、`sysctl` と `launch_activate_socket` が 1 本ずつである
未定義動作の報告は一件も無かった

### 今は検査するものが無い

通った 35 本は、どれも `unsafe` を通らない
`listen.rs` で miri が実際に解釈したのは `parse_proc_args` のような、カーネルの答えを `&[u8]` として読む安全なコードだけである
`unsafe` を持つ側（`sysctl` と `proc_pidinfo` の呼び出し、`mach_host_self`、objc のメッセージ送信、`mmap` した領域への書き込み）は、どれも外部関数の手前で止まる

つまり [設計の外枠](../design/README.md#道具の順序) が miri の対象と書いた「`unsafe` を持つ純粋な部分」が、この木にはまだ一つも無い
CI の job を置かないのはそのためで、置いても native の実行と同じことしか言わない
OS を呼ばずに生ポインタを触るコード（バッファの上の解析を `unsafe` で速くする、といった変更）が入った日に、上のコマンドを CI に足す
それまでは、`unsafe` を足したときに手で一度回すための道具として置く

### 同一ネットワークへの公開で検査するものができた（2026-11-09）

同一ネットワークへの公開（[ADR 0034](../adr/0034-network-ca.md)）が、`crates/jiyu-platform/src/mdns.rs` に `unsafe` を足した
外部関数の手前で止まるものと、OS を呼ばずに生ポインタを触るものに分かれる

miri が呼べない外部関数は次のとおりである

- `getifaddrs`、`freeifaddrs`、`if_nametoindex`（インターフェースの列挙）
- `DNSServiceCreateConnection`、`DNSServiceRegisterRecord`、`DNSServiceRemoveRecord`、`DNSServiceProcessResult`、`DNSServiceRefSockFD`、`DNSServiceRefDeallocate`、`poll`（mDNSResponder への登録）

OS を呼ばずに生ポインタを触るものは次のとおりで、どれも miri で確かめる

- `getifaddrs` が返したリストをたどり、`sockaddr` を `sockaddr_in` として読む `read`
  テストはリストを自分のメモリの上に組み立てて渡す（`mdns::tests::reading_the_list_keeps_only_the_interfaces_a_device_could_reach`）
- DNS-SD の応答が受け取る文脈のポインタを、登録したときの `Slot` として読む `replied` と、そのポインタを持つ `Owned`
  テストは応答をクライアントライブラリと同じ形で呼び、`Slot` を動かしたあとにも呼ぶ（`mdns::bonjour::tests::a_reply_reaches_the_slot_it_was_registered_with`）

`Slot` を `Box` のまま表に入れていた最初の形では、`Box` を動かすことが中身を一意に持つという主張になり、Stacked Borrows のもとでは mDNSResponder が持つポインタを無効にしうる
`Box::into_raw` で得た生ポインタを持つ `Owned` に替え、解放は表から外したときと接続を閉じたあとに一度だけ行う
`getifaddrs` のリストは `IfAddrs` が持ち、どの抜け方でも `Drop` で `freeifaddrs` する

`nix develop .#miri -c cargo miri test -p jiyu-platform --lib -- mdns::tests::reading_the_list mdns::bonjour::tests` は、2 本とも未定義動作の報告なしに通った
外部関数を踏まないため、隔離を外す `MIRIFLAGS` も要らない
CI には `miri` の job としてこの 2 本を足した
macOS の対象として解釈するため、Linux のランナーでも DNS-SD の応答の側まで届く

## コアの一歩

[設計の外枠](../design/README.md#コアの一歩)の三つを入れた

コアの一歩は `State::step(msg, now) -> Effects` になった
作用（永続化の要否、イベント、通知、告知、問い合わせへの答え、変わった設定）は値として返り、tokio のループがそれを配る
以前は問い合わせのメッセージが oneshot のチャネルを抱えていて、一歩の中で送っていた
いまは `Msg::Ask` がメッセージと返事の口を包み、ループが包みを解いてから一歩に渡す
一歩のテストは返った `Effects` を比べる形になり、チャネルを持たない

観測は、走査のたびに待ち受けているプロセスの起動時刻を読み、前回の走査と比べる
起動時刻が変わった PID は別のプロセスであり、そのプロセスについて読んで持っていたもの（所有者、作業ディレクトリ、コマンドラインからの判定）は捨てて読み直し、そのポートの開発サーバーは止まって新しく現れたものとして報告し直す
`sysinfo::System` は走査をまたいで持ち回らず、読むたびに作る
50 件の待ち受けで、起動時刻の読み取りは一走査あたり 50 回のシステムコールであり、計測の段階（`crates/jiyu/tests/scale.rs`）が上限を守っていることを確かめる

場所の在り方は三値になった
行は割り当てのときにファイルシステムの装置番号を記録し、ディレクトリが無いときは、存在する最も近い祖先の装置番号と比べる
違えばマウントごと無い「届かない」、同じなら「消えた」である
回収の周期と名前の引き継ぎの両方が同じ関数に尋ねる
「届かない」場所の行は回収も引き継ぎもされないことを、レジストリの単体テストで確かめる
装置番号は Kani の harness では任意の `Option<u64>` として与え、名前表の不変条件には関わらない

## 判定と縮退の表

開発サーバーの判定は `jiyu_core::judge::judge(&Facts) -> Judgement` の純粋関数になった
事実は検知が読み、判定は何も読まない
起動元（系譜、登録コマンド、`jiyu run` の印）は読むのが高いので、安い事実だけで決まらないときは「起動元を読め」と答え、検知がそれを読んでもう一度尋ねる
除外の理由と既知サービスの一覧も `jiyu-core` に移り、`jiyu-detect` はそれを再輸出する

性質のテスト（`crates/jiyu-core/tests/judgement.rs`）は、事実の全組み合わせを生成して、[設計の外枠](../design/README.md#開発サーバーの判定)の四つの性質を確かめる
結び付けたポートは全てに勝つ、安い事実の除外は起動元に勝つ、起動元は残りを決める、同じ事実には同じ判定、である
512 ケースで 0.05 秒である

縮退の表の各行は、`Item::watch()` で見張りの間隔（または「事象で報告」）を答えるようになった
`fix()`、`name()`、`reach_when_broken()` と合わせて、設計が行に要求する四つがすべて網羅的な `match` になり、行を足して一つでも書き忘れると compile が通らない
デーモンの見張りは、自分の定数ではなく行の答えで間隔を決める

## 文書とコードの一致

[設計の外枠](../design/README.md#文書とコードの一致)が挙げる四つの一致は、`crates/jiyu/tests/docs.rs` の性質のテストであり、`cargo test --workspace` の中で走る
どれも見つけた食い違いを一つ残らず並べてから落ちる

CLI は、clap の定義を `jiyu::args` に置いて `Cli::command()` から読む
要件定義書の CLI の節とガイドのコマンド一覧の `### jiyu ...` の見出しを解析し、サブコマンドの経路、フラグの綴りと値の有無、位置引数の数を比べる
見出しが「まだ実装していない」と断るコマンドは clap に無いこと、clap にあるコマンドは見出しが実装済みとして持つことを確かめる
`jiyu --help` に出ない `daemon reload` と `notification-permission`、clap が自分で足す `help` は比べない
最初の実行が、ガイドの見出しに無かった `init`、`doctor`、`uninstall` の `--yes`、`ca-env` の `--shell`、`daemon run` を拾った

設定の鍵は、設定の型に `Serialize` を付けて、すべての省略可能な値を埋めた表を TOML に書き出し、葉の経路の集合を取る
ガイドの `toml` のコードブロックをすべて設定として読み、読み飛ばした鍵が無いことと、葉の経路の集合が型のものと等しいことを確かめる
プロジェクトごとの表は利用者が名前を付けるため、`projects.<名前>` は `projects.*` に畳む
プロジェクト設定は、ガイドの「いま書ける項目」に挙がる鍵と型の鍵を比べる

フレームワーク互換は、ガイドの「検証済みのもの」の各項目を `playground/` のディレクトリに置く表をテストの中に持つ
項目と表の行が一対一であること、表が指すディレクトリの和が `playground/` の開発サーバー（`node/apps/` の各アプリと、それ以外の各ディレクトリ）と等しいことを確かめる
`playground/` にはテストのファイルが無いため、そこにあるアプリを一覧とみなした

互換性は、要件定義書の「確かめた範囲は」の行から `macOS <版>（ビルド <番号>）` とアーキテクチャと台数を取り、`docs/tech-notes/verification-<年>-<月>.md` の「環境」の節から同じものを取って比べる
ビルド番号の無い版の言及は、機械ではなく版についての主張として読み飛ばす

計測は `cargo xtask measure` に分け、CI では `check` と別のランナーの `measure` ジョブで release ビルドで走る
`cargo xtask ci` は format、lint、test、dependencies の四つになった

## 応答確認の状態機械とプロキシの判断

[判定と縮退の表](#判定と縮退の表)の段階に残っていた二つを入れた

応答確認は `jiyu_core::probe` の状態機械になった
検知がポートに接続して読んだ結果は、HTTP、別のプロトコル、まだ分からない、の三つの答えに畳まれ、`step(pending, answer)` が判定か次の確認までの間隔を返す
「まだ分からない」は何度続いても判定にならず、最初の一分は一秒おき、その後は倍々で三十秒を上限に確かめ直す
以前は六十回で「did not answer HTTP」と除外していたが、それは答えの遅い開発サーバーをその後ずっと URL なしにする形だった
いまは一分たった時点で一度だけ `jiyu ls --all` に「まだ確かめている」と出し、あとで HTTP と分かればその表示は Up が消す
性質のテスト（`crates/jiyu-core/tests/decisions.rs`）は、答えのある応答だけが判定になること、間隔が縮まず上限を越えず最初の一分は一秒であることを確かめる

プロキシの判断は `jiyu_core::proxy` に集めた
待ち受けアドレスからの接続先の選択、画面かどうかの判定、`Origin` と `Referer` の出どころ、上流に見せる値の決定、`Access-Control-Allow-Origin` の戻しである
hyper に触れる側は、ヘッダーを文字列にしてここに渡し、返った値を書くだけになった
見せる値は `Presented::apply` を通してしか取り出せず、`apply` は `#[must_use]` の `Record` を返すため、書き換えたのに記録しない経路は compile が通らない
`Record` は二つのヘッダーそれぞれについて、送られなかった、そのまま、書き換えた、のどれかを持ち、ログの一行はそれをそのまま並べる
性質のテストは、`Referer` の差し替えが `Origin` の有無によらず効くこと、見せた値と記録が一致し送られなかったヘッダーを作らないこと、`0.0.0.0` と `::` とデュアルスタックのどれでも同じ族のループバックに接続すること、`Vary: Origin` が一度だけ足されることを確かめる

## コアの一歩を `jiyu-core` へ

一歩は `crates/jiyu/src/daemon/state.rs` にあり、`jiyu-core` の proptest と Kani が届いていなかった
`jiyu_core::state` へ移し、`crates/jiyu` 側には解釈器だけを残した（1265 行と 348 行）

依存の向きが二つ障害になった
`Effects` が `jiyu_api::Event` を持ち、`jiyu-api` が `jiyu-core` に依存していたため、ビューの型 14 個を `jiyu_core::view` に下ろし、`jiyu-api` が `pub use` で再輸出する形にした
ワイヤーの形も `jiyu_api::Event` という名前も変えていない
手で結び付けたポートの表も `jiyu_core::ports` に下ろし、ファイルの読み書きは `jiyu::registered` に残した

一歩から I/O を二つ剥がした
`Msg::Ask` が `oneshot::Sender` を抱えていたので、解釈器側の `Incoming` に移し、コアの `Msg` からチャネルを無くした
`sweep_reserved` に渡す「そのプロセスは生きているか」は `jiyu_platform` を呼んでいたので、`State::new` の `alive: fn(Process) -> bool` として外から受け取る形にした
名前表が場所の在り方を引数で受け取るのと同じ形である

`jiyu-core` の依存は `serde` と `tracing` だけになった

## 一歩の性質のテスト

`crates/jiyu-core/src/state.rs` の `properties` に、生成した操作列で一歩を駆動するテストを置いた
操作は、Up、Down、Excluded、Reclaim、標準ポートの成否、信頼の成否、Reserve、ポートの結び付けと解除である
長さ 0 を含む 0..24 の列を生成する

確かめる性質は二つである

- **保存の要求は、保存するものが変わったときと厳密に一致する**：`Effects::persist` と `kept_records()` の変化を各歩で比べる
- **一名一行**：どの歩のあとも、同じ名前を二つの行が持たない（ADR 0017）

最初に書いたときは二つとも落ちた

`persist` は等価ではなかった
`State::assign` が `Full` 以外の全経路で `true` を返しており、すでに記録されているプロセスをもう一度報告しても保存を求めていた（#219）
`Registry::up` が `changed` を答える形にして直した。何も触らずに返す経路だけが `false` である

もう一つは性質の書き方が間違っていた
「鍵が一度もらった名前は変わらない」と書いたが、ADR 0017 は「枠の付け替えは行を動かすが、名前は保つ」と言っている
行はポートを移れるため、場所と枠を鍵にするとその移動が改名に見える
ADR の文言どおり一名一行に直した

## 一歩の cargo-mutants

`cargo mutants --package jiyu-core --file crates/jiyu-core/src/state.rs`

| | 生存 | 捕捉 | 不可 |
| --- | --- | --- | --- |
| 性質のテストを書いた直後 | 10 | 27 | 4 |
| 生存を潰したあと | 3 | 34 | 4 |

潰したのは、`Reserve` が回収したときだけ保存を求めること、標準ポートの復帰だけが保留した URL を配ること、連番の付かない URL が何とも衝突しないこと、ポートの結び付けと解除が残りを答えること、`Effects::none`（`Default::default` と同じなので消した）である

残る 3 つは検査の穴ではない

- `State::health` と `State::ports` の取り出しは解釈器だけが使う。`--package jiyu-core` は `crates/jiyu` のテストを走らせないため、この計測からは見えない
- `item == Item::StandardPorts && self.assigns_urls()` の `&&` を `||` にする変異。ここでは等価だと書いたが、誤りだった（[等価だと書いた変異が等価でなかった](#等価だと書いた変異が等価でなかった)）

## `jiyu-core` 全体の cargo-mutants

`cargo mutants --package jiyu-core`

| | 生存 | 捕捉 | 不可 | 時間切れ |
| --- | --- | --- | --- | --- |
| 一歩を移したあと | 18 | 336 | 72 | 1 |
| 生存を潰したあと | 9 | 352 | 72 | 1 |

生存率は 18/354 から 9/361 になった

潰したついでに不具合が一つ出た（#220）
`Health::set_declined` を `()` に置き換える変異が生き残っており、何もその働きを見ていないという意味だった
実際、断った項目の行は次の点検まで `declined: false` のままで、直すためのコマンドを出し続けていた
`jiyu ls` の先頭にも問題として並ぶ
点検の間隔は項目ごとで、信頼は一時間である
断った直後から一時間、断ったはずの項目が「`jiyu trust` を実行してください」と出ることになる
要件の「利用者が断った項目は、利用者の選択として扱い、通知せず、直すよう促さない」に反する
`set_declined` が、次の点検で `report` が出すのと同じ三つ（`declined`、`lost`、`fix`）をその場で出し直す形にした

ほかに足したのは、経路のスナップショットの問い合わせと空判定、`Rewrites` の空判定、読み飛ばした鍵の空判定、場所の装置番号が行に載ること、借りた行が使われなかったときに残ること（`drop_unused`）である

残る 9 つは検査の穴ではない

- `State::health`、`State::ports`、`Health::declined` の取り出しは解釈器だけが使う。`--package jiyu-core` は `crates/jiyu` のテストを走らせないため、この計測からは見えない
- `judge.rs`、`table.rs`、`unknown.rs` の `Display` と `expecting` は文言だけを返す
- `compat.rs` の `64 * 1024` は上限の定数で、値そのものを主張するテストは同語反復になる
- `item == Item::StandardPorts && self.assigns_urls()` の `&&` を `||` にする変異。ここでも等価だと書いたが、誤りだった（[等価だと書いた変異が等価でなかった](#等価だと書いた変異が等価でなかった)）

`label.rs` の `trim_hyphens` の `-=` を `/=` にする変異は時間切れになる（無限ループ）
生存ではないが、20 秒を待つぶん計測が延びる

## `jiyu-detect` の cargo-mutants

`cargo mutants --package jiyu-detect`

| | 生存 | 捕捉 | 不可 |
| --- | --- | --- | --- |
| 最初 | 17 | 97 | 27 |
| 生存を潰したあと | 6 | 108 | 27 |

`jiyu-core` の 5% に対して、この crate は 15% から始まった
検査のなかった関数がそのまま残っていたためである

足したのは次のものである

- `Settler::is_reported` と `Settler::forget`。手で結び付けたポートを付け替えたとき、サーバー自身は変わらないので、忘れさせないと再起動まで何も報告されない（ADR 0024）
- `device_of` が存在しないパスに `None` を返すこと。定数を返しても前のテストは通っていた
- `in_serving_dir`。検査が一つも無かった。名前が serving のディレクトリであることと、Worktree そのものでないことの両方が要る
- `branch_is_gone` が `packed-refs` の無いリポジトリでも判定できること
- `went_away` が、相手が切ったのとそれ以外を分けること。前者だけが判定を保留にする

残る 6 つは観測できない変異である

- `origin_url` の `#` と `;` の読み飛ばしを `||` から `&&` にしても振る舞いが変わらない。コメント文字は行に残るため、読み飛ばさなくても `[` で始まる節にも `url` という鍵にも一致しないためである。防御としては残すが、この関数の出力からは見えない
- `ask` の本体の開始位置（`end + 4`）の算術。`compat::detect` は本体を `contains` で見るため、数バイトずれても同じ答えになる
- `MAX_HEAD` の `64 * 1024`。値そのものを主張するテストは同語反復になる

## `jiyu-pki` の cargo-mutants

`cargo mutants --package jiyu-pki`

| | 生存 | 捕捉 | 不可 |
| --- | --- | --- | --- |
| 最初 | 8 | 54 | 21 |
| 生存を潰したあと | 2 | 60 | 21 |

生き残っていたのは、証明書の有効期限の境目と、リーフのキャッシュの上限である
どちらも[設計の外枠](../design/README.md#pki-と信頼ストア)が名指しで書いている規則で、検査が無かった

- `still_good` の境目。残りがちょうど `RENEW_BEFORE` のときは足りない、を足した。`<` を `<=` にする変異が生きていた
- キャッシュの上限。`CACHE_LIMIT` 件入れてもう一件入れると、最後に使ったものは残り、いちばん古いものが落ちることを確かめる。`>=` の向き、`&&`、`!` の三つが同時に落ちる
- `ca::root_path` と `ca::exists` が同じファイルを指すこと
- `supported_verify_schemes` が空でないこと。空だとハンドシェイクで合意するものが無くなり、HTTPS の開発サーバーへ転送できなくなる

残る 2 つは穴ではない

- `Debug for Resolver` は文言だけを返す
- `ResolvesServerCert::resolve` は `jiyu-proxy` の TLS の結合テスト（`crates/jiyu-proxy/tests/tls.rs`、`reuse.rs`、`latency.rs`）が通す。`--package jiyu-pki` はそれらを走らせないため、この計測からは見えない

## `jiyu-proxy` の cargo-mutants

`cargo mutants --package jiyu-proxy`

| | 生存 | 捕捉 | 不可 | 時間切れ |
| --- | --- | --- | --- | --- |
| 最初 | 20 | 110 | 75 | 3 |
| 生存を潰したあと | 6 | 125 | 75 | 2 |

いちばん重いのは疑いの三条件だった
接続を拒まれた宛先を名前に対して保持する仕組みで、[設計の外枠](../design/README.md#転送)が「利用者のクッキーや `Authorization` ヘッダーがそのプロセスへ渡る」ことを防ぐために置いたものである
`is_suspect` の三つの `||` も `clear_suspect` も、検査が無かった

足したのは次のものである

- 疑いが解ける三つの筋のうち、宛先が変わったときと、経路が publish し直されたときと、応答が返ったとき。時間で明ける筋だけは 2 秒待つことになるので置いていない
- 別の名前を疑っても、先に疑っていた名前の分が落ちないこと
- `RouteHub` の版が publish ごとに一つずつ進むこと。`is_suspect` が「自分の知っていることが追い越されたか」を見るのがこれである
- ポート 80 の待ち受けが、同じ名前の HTTPS へ 307 で返すこと（`crates/jiyu-proxy/tests/redirect.rs`）。関数まるごとを `()` に置き換える変異が生きていた
- `/__jiyu/events` の GET だけが再読み込みの合図であること
- `wait_for_server` が、疑われていない名前をすぐ試すこと。`tokio` の時計を止めて、待った長さそのものを確かめる（テストの所要時間ではなく）
- `origin_of` と `wants_upgrade`

残る 6 つは穴ではない

- `mark_suspect` の掃除の `<` を `<=` にする変異は、境目がちょうど `SUSPECT_FOR` のときしか差が出ない。`std::time::Instant` なので `tokio` の時計を止めても動かせず、2 秒待つテストは `test` の段階に置かない
- `read_capped` の三つは、どれも上限を超えたときに本体を溜めるか流すかの違いで、呼び手が受け取るバイト列は変わらない。記憶の使い方の話であり、応答からは見えない
- `Display for Millis` は文言、`empty` の `Default::default()` は同じ空の本体である

時間切れ 2 つ（`accept` が `None` を返す、`forward` の `&&`）は生存ではない
どちらもテストが止まらなくなる変異で、24 秒の上限に当たっている

## `jiyu-platform` の cargo-mutants

`cargo mutants --package jiyu-platform`

| | 生存 | 捕捉 | 不可 | 時間切れ |
| --- | --- | --- | --- | --- |
| 最初 | 137 | 170 | 29 | 1 |

生存率は 44% で、ほかの crate と桁が違う
この数字をほかと並べて読んではいけない

この crate は[検証の方針](../design/README.md#検証の方針)が「人が確かめる層」と名指しした側である
キーチェーン、launchd、`/etc/resolver`、通知、`open(1)` との受け答えで、変異が生き残るのは検査が足りないからではなく、機械で確かめないと決めた範囲だからである
生存の内訳もそのとおりになっている

| ファイル | 生存 | 中身 |
| --- | --- | --- |
| `listen.rs` | 46 | ほとんどが `mod macos` の syscall の包み |
| `notify.rs` | 23 | 通知の送出 |
| `trust.rs` | 21 | `security(1)` の呼び出し |
| `service.rs` | 16 | `launchctl` の呼び出し |
| `resolver.rs` | 8 | `/etc/resolver` の読み書き |
| `paths.rs` | 6 | 環境変数の読み取り |
| `usage.rs` | 5 | `getrusage` と `/proc/self/statm` |
| そのほか | 12 | |

この計測から意味を取り出せるのは、純粋な部分に限られる
そこに足したのは次の二つである

- `parse_proc_args` の二つの筋。領域が引数の数に届かず、しかも最後に NUL が無いまま終わる場合と、引数の数が 0 の場合。どちらも `argv.len() < argc || argv.is_empty()` の行に届く唯一の入り方で、既存のテストはその手前の分岐で返っていた
- `control_socket_in` が空の `XDG_RUNTIME_DIR` を無視すること。Linux だけの筋なので、この Mac の計測では等価な変異に見える。Linux の CI で効く

残りのうち、次のものは変異が等価である

- `usage.rs:114` は `#[cfg(not(target_os = "macos"))]` の側で、macOS では compile されない
- `usage.rs:108` の `read < size` を `>` にしても、`proc_pidinfo` が成功すれば `read == size`、失敗すれば零で埋めた構造体を読むので同じ零になる

`jiyu-platform` の検査は、この数字ではなく[実機検証の記録](verification-2026-09.md)で読む

## 計測の範囲について（先の表の読み方）

上の crate ごとの表は `cargo mutants --package <名前>` で取った
cargo-mutants は既定で、変異させた crate のテストだけを走らせる
`--package` は変異させる場所を選ぶ指定であって、走らせるテストを選ぶ指定ではない

つまり上の数字は「その crate のテストだけで見たときの生存」である
ほかの crate から使われているだけの関数は、実際には検査されていても生存に数えられる
低く出ることはなく、高めに出る

`--test-workspace=true` を足すと、変異ごとにワークスペース全体のテストが走る
`jiyu-core/src/state.rs` で確かめた

| | 生存 | 捕捉 | 不可 | 時間切れ |
| --- | --- | --- | --- | --- |
| `--package jiyu-core` | 3 | 33 | 4 | 0 |
| `--test-workspace=true` | 0 | 35 | 4 | 1 |

`State::health` と `State::ports` は前者では生存していたが、後者では捕まる
`crates/jiyu` のテストが読んでいるためである

全体を回すときは `--test-workspace=true` を付ける
そのぶん一つあたりが遅くなるので、定期実行の側に置く

## このブランチの `--in-diff`

[CI と費用](../design/README.md#ci-と費用)が PR のゲートとして指定している回し方である

`git diff main...HEAD -- 'crates/**/*.rs' > branch.diff`
`cargo mutants --workspace --in-diff branch.diff`

| | 生存 | 捕捉 | 不可 | 時間切れ |
| --- | --- | --- | --- | --- |
| 最初 | 9 | 58 | 18 | 3 |
| 生存を潰したあと | 3 | 64 | 18 | 3 |

88 の変異を 4 分で回せる
`crates/jiyu` 全体は 1180 の変異があり、1 つあたり 20 秒（結合テストが実プロセスを起動するため）で数時間かかる
全体は定期実行の側に置く、という設計の判断はこの差である

潰したのは次のものである

- `records::reclaim_deleted`。削除された Worktree の名前を回収する周期の処理で、検査が一つも無かった。関数まるごとを `()` にする変異も、`!gone.is_empty()` の `!` を消す変異も生きていた。後者は、何も消えていないのに毎周期コアへ空の一覧を送る書き換えである
- コアを回す輪（`jiyu::daemon::state::run`）が、健全性の履歴・利用者の選択・結び付けたポートを publish すること。どれも読む側は別のタスクで、テストは `handles.view` しか見ていなかった
- `GET /v1/ports` が結び付けを読み返せること。既存のテストは結び付ける前と解いたあとの「空である」しか見ておらず、空を返す変異が生きていた

残る 3 つのうち 2 つ（`State::health`、`State::ports`）は上のとおり測り方の問題で、実際には捕まる
`State::step` の `&&` は `--test-workspace=true` では時間切れになる。等価な変異ではなく、書き換えるとどれかのテストが止まらなくなる

## 等価だと書いた変異が等価でなかった

`State::step` の `item == Item::StandardPorts && self.assigns_urls()` の `&&` を `||` にする変異を、二度「等価である」と書いた
どちらも間違いだった

読み違えたのは、標準ポートが**戻ってくる**場合しか考えなかったことである
`Msg::Health` のこの腕には、標準ポートが**壊れていると報告される**場合も来る
点検は項目ごとの間隔で回り続けるので（`Item::watch`）、ポートを失ったままの機械は何度もそう報告する

そのとき `assigns_urls()` は偽である（直前の `report` が `Some(false)` を入れたばかりだからである）
`&&` なら何も起きない
`||` だと `item == Item::StandardPorts` が真なので `assign_withheld` が走り、URL を配れない状態のまま保留していた開発サーバー全部に名前を配る

`the_ports_reported_broken_again_does_not_hand_out_the_urls_held_back` を足して、変異を入れると落ちることを確かめた

なぜ気付かなかったかは、そのまま道具の順序の話である
cargo-mutants は「テストが気付かない書き換え」を挙げるところまでが仕事で、それが等価かどうかは人が判断する
その判断を、間隔を置いて二度、同じ読み違えでした
生存を「等価だ」と片付けるときは、変異を実際に入れてテストが通ることを確かめる — 通ったうえでなお等価と言えるかを考える — のでなければ、ただの推測である

## `--test-workspace` を CI に足した

PR の `mutants` ジョブが落ちた
生存 3 のうち 2 つ（`State::health`、`State::ports`）は上に書いた測り方の問題で、1 つは上の読み違えだった

ジョブは `cargo mutants -p jiyu-core --in-diff pr.diff -j 2` で、`--test-workspace` が無かった
`--test-workspace=true` と `--timeout 120` を足した
後者は、cargo-mutants が基準の実行時間から自動で決める上限が、ワークスペース全体のテストには短すぎて、通る変異が時間切れとして記録されるためである

一つの変異がワークスペース全体のテストを一度回すことになるので、crate 全体を回す定期実行は一時間では終わらない
`timeout-minutes` を 180 にした

## 出典

- [Rust の cargo-mutants、proptest、kani、miri を組み合わせた検証](https://zenn.dev/mizchi/articles/rust-mutants-proptest-kani)（道具の順序、参照モデル、長さ 0 の操作、harness 自身の変異）
- [Kani Rust Verifier](https://model-checking.github.io/kani/)
- [cargo-mutants](https://mutants.rs/)
