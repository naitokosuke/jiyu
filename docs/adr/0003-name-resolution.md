# 名前解決を OS とブラウザの組み込み解決に委ねる

## 状態

採用

## 文脈

`<branch>.<repo>.localhost` を loopback へ解決させる必要がある
方法は、常駐 DNS を全クライアントに向ける、`/etc/hosts` へ名前ごとに書き込む、OS とブラウザの組み込み解決に任せる、の三つに分かれる

`/etc/hosts` への書き込みは URL を割り当てるたびに特権を要し、日常の運用を一般ユーザーの権限で完結させる方針と両立しない

## 決定

追加設定なしで解決できる環境ではそれに委ね、成立しない環境でのみ補助設定を段階的に足す

macOS 26 以降、systemd-resolved を備えた Linux、全 OS の Chrome、Firefox、Edge は追加設定なしで解決する
解決できない環境では、初回に一度だけ `/etc/resolver/localhost` を設置して内蔵 DNS へ向ける
最終フォールバックは `/etc/hosts` への個別追記とし、既定では使わず明示要求時のみ登録と撤去を行う

設置するかどうかは OS の版ではなく、実際に名前が解決されるかで決める（[#121](https://github.com/naitokosuke/jiyu/issues/121)）
解決できる環境では何も尋ねず、パスワードも求めない

## 根拠

Chrome は 2015 年以降、Firefox は 84 以降、`.localhost` 終端の名前を OS リゾルバも hosts も見ずに loopback へ解決する
Safari はブラウザ内ハードコードを持たず OS リゾルバに依存するため、macOS 26 の OS 合成が入るまでは解決に失敗する

`/etc/resolver/<domain>` はドメイン単位の supplemental resolver をポート指定つきで定義でき、設置に root が要るのは一度きりである
puma-dev がこの方式で非特権ポートの自前 DNS を長年運用している

## 帰結

macOS 15 以前で `/etc/resolver/localhost` の設置を拒否すると、Safari と curl では解決が失敗し、Chrome、Firefox、Edge のみの利用へ縮退する
glibc 単体や musl（Alpine）は loopback を合成しないため、`/etc/hosts` 追記へ縮退する

ブランチ名を `/etc/hosts` やシェルへ渡す前のサニタイズが要る
portless はブランチ名を未サニタイズで `/etc/hosts` へ渡してコマンドインジェクションを招いた

macOS 27 では、`/etc/resolver` も `/etc/hosts` の記述もない状態で、任意の深さの `*.localhost` が `::1` と `127.0.0.1` に解決されることを確かめた（[実機検証の記録](../tech-notes/verification-2026-09.md)）
`::1` と `127.0.0.1` のどちらが先に返るかは呼び出し方によって異なるため、プロキシは IPv4 と IPv6 の双方のループバックで待ち受ける必要がある

macOS 26 以降では `/etc/resolver/localhost` を設置しないため、resolver の定義と OS の合成のどちらが優先されるかは問題にならない
macOS 15 以前で `/etc/resolver/localhost` が働くかは実装時に確かめ、働かない場合の扱いも[実装時に確認する事項](../tech-notes/implementation-checks.md)に定めてある

## 実装

内蔵 DNS と補助設定を実装した（[#121](https://github.com/naitokosuke/jiyu/issues/121)）
作ったものと、作らなかったものを記録する

### 待ち受け

内蔵 DNS は `127.0.0.1` の UDP 8453 番で待ち受ける
特権ポートでは起動のたびに root が要り、それは resolver ファイルで避けたはずのものである
resolver ファイルがポートを取れるため、非特権ポートで足りる（resolver(5)）
番号は縮退時の 8480（80）と 8443（443）に倣い、53 を同じ前置きにした

待ち受けるのは IPv4 のループバックだけである
resolver ファイルが名指しするのは `127.0.0.1` だけで、それより広く bind すれば、ループバックのアドレスしか返さないサーバーの口をネットワークへ開くことになる

ポートは設定項目にしていない
resolver ファイルがポートを記録するため、動くポートは `/etc` への書き込みをそのたびに伴う

### 答える範囲

jiyu が名前を割り当てる TLD と、その下のすべての名前にだけ答える
答えは常にループバックで、A は `127.0.0.1`、AAAA は `::1` である
ゾーンの中身はこれで全部であり、引くものがないため、問い合わせをどこかへ転送する経路そのものを持たない

TLD の外の名前は REFUSED を返す
これがマシンのリゾルバではないことの実体であり、転送の不在はコードの経路としても一箇所に閉じている

TLD の下で A と AAAA 以外の型（macOS が A のたびに引く HTTPS レコード、MX、TXT など）は、レコードを持たない NOERROR で答える
REFUSED で答えると、名前そのものが無いと読まれてほかを探しに行かせてしまう

### いつ動くか

デーモンは、resolver ファイルが自分を指しているときだけ DNS を上げる
問い合わせを 8453 番へ送るのはこのファイルだけであり、無ければ誰も尋ねない口が開くだけである
ファイルの中身で判断するため、同じドメインについて別のツールが置いたファイルを自分のものと数えることはない

`jiyu init` はデーモンを登録する前にファイルを置き、`jiyu doctor --fix` は置いたあとでデーモンを起動し直す
どちらもファイルが先で、デーモンの起動が後である

### DNS のライブラリ

使わず、ワイヤ形式を自分で書いた
ゾーンが一つの接尾辞と二つのアドレスに尽きるため、要るのはヘッダと質問一つの読み取りと、固定のレコードの組み立てだけである
クレートを一つ足すより短く、依存を 290 から 183 へ減らした判断とも揃う（[依存の見直し](../tech-notes/dependencies-2026-09.md)）

### 作らなかったもの

TCP では待ち受けない
答えは 1 つの A か AAAA で、切り詰めが起きないため TC ビットを立てることがなく、resolver が TCP へ切り替える理由がない

EDNS の OPT レコードは返さない
返さないことが EDNS 非対応の表明であり、resolver はそれを解する

`jiyu hosts` による `/etc/hosts` への個別追記は引き続き未実装である
これは補助設定が働かなかったときの最後の手段であり、先に作る意味がない

Linux には `/etc/resolver` に当たる仕組みがなく、この経路は macOS だけである
解決できない Linux では、`jiyu doctor` が systemd-resolved か `/etc/hosts` を要ることを述べる

### 実機で確かめていないこと

開発機は macOS 27 で、`*.localhost` を追加設定なしに解決する
したがって resolver ファイルを置く経路そのものは、この機械では通らない
内蔵 DNS はテストで直接 bind して問い合わせ、答えを検証している
`/etc/resolver/localhost` を置いて Safari と curl が解決するところまでの確認は、解決しないマシンでの作業として残る（[実装時に確認する事項](../tech-notes/implementation-checks.md)）

## 参照

[名前解決](../tech-notes/name-resolution.md)、[実装時に確認する事項](../tech-notes/implementation-checks.md)
