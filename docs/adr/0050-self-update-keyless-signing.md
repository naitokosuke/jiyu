# `jiyu self-update` は、リリースの Sigstore bundle を手元で検証し、リリース用のワークフローがそのタグからビルドしたアーカイブだけを入れる

## 状態

採用。
[ADR 0046](0046-self-update.md) のうち、取得したものの確かめ方を置き換えます。

## 文脈

[ADR 0046](0046-self-update.md) は、アーカイブを同じリリースの `.sha256` だけで照合します。
これは途中で切れた取得を見つけますが、差し替えられたアーカイブは見つけません ([#438](https://github.com/naitokosuke/jiyu/issues/438))。

v0.2.0 から、`.github/workflows/release.yml` はアーカイブのビルドの来歴を `actions/attest` で記録し、その Sigstore bundle を `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` としてリリースに添付します ([#552](https://github.com/naitokosuke/jiyu/issues/552))。
検討の経緯と比較は [提案書](https://github.com/naitokosuke/jiyu/pull/526) にあります。

## 決定

`jiyu self-update` は、アーカイブと `.sha256` に加えて bundle を取得し、何かを置き換える前に `sigstore-verify` (sigstore/sigstore-rust) で手元で検証します。
bundle のないリリースには更新しません。
検証を飛ばす手段は設けません。

信頼の起点は、`sigstore-verify` が埋め込む Sigstore の public-good の trusted root です。
TUF で更新はせず、更新時の通信先は増えません。
GitHub の private instance の root は使いません。

`VerificationPolicy::new` には、入れるタグそのものを含む `https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/vX.Y.Z` と、`https://token.actions.githubusercontent.com` を渡し、`skip_*` は呼びません。
証明書、透明性ログ、identity の検証がすべて済んだことを確かめます。

そのうえで、証明書の次の値をすべて完全一致で確かめます。

| 値 | 期待する値 |
|---|---|
| OIDC issuer | `https://token.actions.githubusercontent.com` |
| Build Signer URI と Build Config URI | SAN と同じ URI |
| Source Repository Ref | `refs/tags/vX.Y.Z` |
| Source Repository Identifier | `1340210621` |
| Source Repository Owner Identifier | `102337893` |
| Runner Environment | `github-hosted` |
| Build Trigger | `push` |

in-toto の statement は、predicate type が `https://slsa.dev/provenance/v1` で、subject が `jiyu-aarch64-apple-darwin.tar.gz` の一つだけで、その SHA-256 が取得したアーカイブと一致することを確かめます。

取得は GitHub のリリースの host へ HTTPS でだけ行い、アーカイブは 64 MiB、ほかは 1 MiB を上限とします。
展開した `jiyu` は通常のファイルでなければならず、`--version` がタグの版を出さなければ置き換えません。

## 根拠

鍵を持たない署名では、漏れたり失われたりする長期の秘密鍵がなく、回す鍵もありません。
GitHub Actions はすでにリリースをビルドして公開しており、それが破られれば secret に置いた鍵も守れません。

タグそのものを固定するので、正しく署名された v0.2.0 を v0.3.0 として渡すことはできません。
リポジトリと所有者の数値の ID は名前を変えても変わらないため、手元での検証でも改名や同名の別リポジトリを見分けられます。

`sigstore-verify` は `sigstore` の organisation が保守し、aws-lc-rs を使います。
バイナリは約 2.4 MB 大きくなります。
`curve25519-dalek` が検証のためだけに入りますが、jiyu の TLS は引き続き aws-lc-rs だけを使います ([ADR 0045](0045-post-quantum-key-exchange.md))。
TUF は、さらに 2.1 MB と二つ目の HTTP client と MPL-2.0 の crate を加えるため使いません。

## 帰結

この検証を持つ版からの更新は、すべて検証されます。
v0.1.x から v0.2.0 への更新と、v0.2.0 からこの検証を持つ版への更新は `.sha256` だけで行われるため、所有者が公開直後に `gh attestation verify` で確かめます。

Sigstore が鍵を入れ替え、手元の jiyu の知らない鍵で署名されたリリースは拒みます。
改ざんされた bundle と見分けられないため、理由を推測せず、署名を検証できなかったことと、手で導入する方法だけを伝えます。
信頼の根 (trusted root) は jiyu のバイナリに埋め込まれ、実行時に取りに行きません。
このため Sigstore の鍵の入れ替えより前に、新しい信頼の根を持つ jiyu を出しておく必要があります。
手元の検証器が拒む bundle を公開の前に見つけるために、`release.yml` は、ビルドしたバイナリ自身に bundle を検証させます ([#622](https://github.com/naitokosuke/jiyu/issues/622))。
来歴を記録するジョブのあと、権限を持たない macOS のジョブがアーカイブから `jiyu` を取り出し、`jiyu verify-release <タグ> <アーカイブ> <bundle>` を実行します。
これは `jiyu self-update` と同じ検証で、一覧に出さないコマンドです。
拒まれた場合は公開のジョブへ進まないため、その版の `jiyu self-update` が拒むリリースは公開されません。

`release.yml` が使うアクションは、版のタグではなくコミットの SHA で指定します ([#1056](https://github.com/naitokosuke/jiyu/issues/1056))。
タグは動かせるため、ビルドの前に動くアクションのタグが動くと、中身の違うバイナリに正しい来歴が付いてしまうからです。

次の二つは、受け入れる危険です。

* 新しいリリースを隠すこと (freeze)。GitHub の応答を握る者は、`/releases/latest` を古いリリースへ向けられます。古いリリースへは更新しないため、更新が止まるだけです。透明性ログと immutable releases により、差し替えは後から見えます。
* タグを作り直すこと。`v*` のタグを作成、移動、削除できるのはリポジトリの管理者だけで (タグの ruleset `release tags`)、公開したリリースのタグは immutable releases が固定します。管理者のアカウントを握られた場合は、そのアカウントで作ったタグも署名されます。

`release.yml` のファイル名、`push` のトリガー、GitHub のホストのランナーを変えると、それ以前の jiyu は更新を拒みます。

来歴は `actions/attest` で記録します。
jiyu が固定するのはワークフローの identity であり、どの action が記録するかには依存しません。

リリース用の environment は設けず、environment の値も固定しません。
タグの ruleset により、リリースを始められるのは所有者だけです。
個人のリポジトリで承認者を必須にしても、承認するのは同じ人であり、独立した確認にはなりません。
ほかの人が書き込みの権限を持つことになったら、この判断を見直します。

## 参照

[提案書](https://github.com/naitokosuke/jiyu/pull/526)、[`jiyu self-update` は、最新のリリースを SHA-256 で照合してから、バイナリを同じ場所で置き換える](0046-self-update.md)、[GitHub Docs: verifying attestations offline](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/verify-attestations-offline)。
