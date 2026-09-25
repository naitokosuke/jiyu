# 検証の道具の試行（2026-09-25）

[設計の外枠](../design/README.md#検証の方針)が定める道具のうち、Kani と cargo-mutants をこのリポジトリで実際に動かした記録である
確度はいずれも「確認できた（ローカル実機で確認）」で、機械は macOS 27.0 の Apple Silicon、`nix develop` の中である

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

`.github/workflows/kani.yml` が、`jiyu-core` に触れる変更と日次で `cargo kani -p jiyu-core` を回す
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

`.github/workflows/mutants.yml` が、PR では `--in-diff` で差分に触れる変異だけを、日次で crate 全体を回す

## 出典

- [Rust の cargo-mutants、proptest、kani、miri を組み合わせた検証](https://zenn.dev/mizchi/articles/rust-mutants-proptest-kani)（道具の順序、参照モデル、長さ 0 の操作、harness 自身の変異）
- [Kani Rust Verifier](https://model-checking.github.io/kani/)
- [cargo-mutants](https://mutants.rs/)
