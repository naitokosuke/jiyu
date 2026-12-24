# 導入と撤去

jiyu の準備は、マシンごとに一度 `jiyu init` を実行するだけです。
プロジェクトごとの準備は必要ありません。
clone した直後のリポジトリでも、普段の起動コマンドで URL が届きます。

## 動く環境

jiyu が URL を割り当てるのは、macOS 26 以降です。
実機で確認してあるのは macOS 27.0 の Apple Silicon だけで、macOS 26 と Intel の Mac は動く見込みにとどまります。
Linux では、デーモンは起動して開発サーバーも見つかります。
systemd の利用者のサービスがある環境では、`jiyu init` が jiyu の複製に標準ポートを取る権限を一度だけ sudo で付け、URL を割り当てます。
ただし、この経路は Linux の実機ではまだ確かめておらず、信頼ストアへの登録、名前解決の補助設定、通知は Linux では使えません。
それぞれの根拠は、[要件定義書の互換性](../requirements.md#互換性)で説明しています。

## 導入する

jiyu は単一のバイナリで、Homebrew かインストールスクリプトで導入します。
ほかに事前に入れておくものはありません。

インストールスクリプトは、GitHub のリリースから Apple Silicon 向けのバイナリを取得し、`~/.local/bin` に置きます。

```sh
curl -fsSL https://raw.githubusercontent.com/naitokosuke/jiyu/main/install.sh | sh
```

置く場所は `JIYU_INSTALL_DIR` で、版は `JIYU_VERSION` (`v0.2.0` など) で変更できます。
インストールスクリプトはシェルの設定ファイルを変更しません。
置いた場所が `PATH` に無ければ、そのことを伝えます。

v0.2.0 からのリリースでは、アーカイブのビルドの来歴を GitHub の attestation として記録し、SBOM (`jiyu-aarch64-apple-darwin.cdx.json`) を添付します。
インストールスクリプトと `jiyu self-update` が照合するのは SHA-256 だけです。
取得したアーカイブがこのリポジトリのワークフローでビルドされたことを確かめるには、次を実行します。

```sh
gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu
```

リリースに添付した `jiyu-aarch64-apple-darwin.tar.gz.sigstore.json` を `--bundle` で渡すと、GitHub の API に attestation を問い合わせずに確かめます。

```sh
gh attestation verify jiyu-aarch64-apple-darwin.tar.gz -R naitokosuke/jiyu --bundle jiyu-aarch64-apple-darwin.tar.gz.sigstore.json
```

Homebrew では、このリポジトリを tap として追加してから導入します。

```sh
brew tap naitokosuke/jiyu https://github.com/naitokosuke/jiyu
brew install naitokosuke/jiyu/jiyu
```

Intel の Mac 向けのバイナリは配布しないため、Intel の Mac では、このリポジトリを clone し、`rust-toolchain.toml` の Rust でビルドしてください。

## jiyu init を実行する

導入したら、次のコマンドを実行します。

```sh
jiyu init
```

`jiyu init` は次の項目を順に示し、項目ごとに許可を求めます。

* 手元専用の認証局 (Root CA) を作り、OS とブラウザに信頼させる。
* 必要な環境でだけ、名前解決の補助設定を入れる。
* SSR 用の環境変数を設定するための一行を、シェルの設定ファイルに追記する。
* 常駐デーモンを、ログイン時に自動で起動するよう登録する。URL からポート番号をなくすため、あわせて標準ポート 80 と 443 を使えるようにする。
* デスクトップ通知を jiyu の名前で出す準備をする。

どの項目も推奨の選択が既定値になっているため、Enter を押していけば完了します。
OS の認可ダイアログが出る項目では、出ることを事前に知らせます。
自動起動と標準ポートは、一つの質問でまとめて尋ねます。
これを断ると、`jiyu init` はそこで終わり、デスクトップ通知の準備はしません。
launchd から起動されないデーモンは標準ポート 80 と 443 を持てないため、この状態の jiyu は URL を一つも割り当てません。
`jiyu init` は、断られたその場でそのことを伝えます。
あとから有効にするときは、`jiyu doctor --fix` を実行するか、`jiyu init` をもう一度実行してください。

ほかの項目は、断っても jiyu を使うことができます。
たとえば認証局の登録を断ると、ブラウザは警告を経由して URL を開くことになります。
それでも、URL の割り当てはそのまま動きます。
断った項目は `jiyu doctor` に表示され、あとから `jiyu doctor --fix` で有効にすることができます。
jiyu が断った項目について通知したり、直すよう促したりすることはありません。

認証局は、jiyu が割り当てる名前とループバックのアドレスの証明書しか作れないように制約してあります。
信頼させても、ほかのサイトの通信を偽装できる鍵を手元に置くことにはなりません。

## 名前解決の補助設定

`.localhost` の名前は、ほとんどの環境で追加の設定なしに解決されます。
macOS 26 以降と systemd-resolved を備えた Linux、それに Chrome、Firefox、Edge は、この名前を自前で解決します。
この環境では、`jiyu init` は何も尋ねず、パスワードも求めません。

`jiyu init` が尋ねるのは、実際に名前を引いてみて解決されなかったときだけです。
OS の版では判断しません ([ADR 0003](../adr/0003-name-resolution.md))。

解決されない環境では、`/etc/resolver/localhost` を置いてよいかを尋ねます。
このファイルは、`.localhost` で終わる名前の問い合わせだけを、jiyu 自身の DNS (`127.0.0.1` の 8453 番) へ送ります。
jiyu の DNS が答えるのは `.localhost` の名前だけで、答えは常にループバックです。
ほかへ問い合わせを転送することはありません。
それ以外の名前は拒否するため、マシンの名前解決がこの DNS を経由するようにはなりません。

同じ場所に jiyu の書いたものではないファイルがすでにある場合は、尋ねずに、置き換えないことを伝えます。
`*.localhost` を jiyu の DNS へ送りたいときは、`sudo mv /etc/resolver/localhost /etc/resolver.localhost.bak` で `/etc/resolver` の外へ退けてから実行し直してください。

このファイルの書き込みには、sudo のパスワードが必要です。
パスワードが必要なのは最初の一度だけです。
以降は、デーモンが起動するときにこのファイルを読み、自分が指されていれば DNS を立ち上げます。

この設定を断っても、jiyu を使うことはできます。
Chrome、Firefox、Edge は、URL をそのまま開くことができます。
Safari、curl、SSR から届かない状態は `jiyu doctor` に表示され、あとから `jiyu doctor --fix` で有効にすることができます。

## 導入した直後

`jiyu init` の時点ですでに動いている開発サーバーにも、URL を割り当てます。
このときはブラウザで開かず、通知もしません。
代わりに、割り当てた URL を `jiyu init` の最後に一覧で示します。

あとは普段どおり開発サーバーを起動してください。
数秒で URL が割り当てられ、ページを表示する開発サーバーなら、ブラウザが手前に出ないまま新しいタブでその URL を開きます。
通知を許可していれば、あわせてデスクトップ通知も出ます。
割り当てた URL は `jiyu ls` で一覧でき、プロジェクトのディレクトリで `jiyu open` を実行すると、そのプロジェクトの URL を開けます。
`jiyu init` は、最後にこのことを次のように示します。

```text
That's all. Start a dev server as usual; within a few seconds jiyu gives it a URL and opens it in a background browser tab, with a notification.
`jiyu ls` lists the URLs, and `jiyu open` opens the one for the project you are in.
Restart terminals that were already open, so SSR in them trusts jiyu's CA.
```

シェルの設定ファイルへの追記は、次に開くターミナルから効きます。
すでに開いているターミナルで起動した開発サーバーの SSR は jiyu の認証局を信頼しないため、そのターミナルは開き直してください。
`jiyu init` が追記したときは、最後の行でもこのことを繰り返します。

## 更新する

Homebrew で導入した場合は、`brew upgrade` で更新します。

```sh
brew upgrade jiyu
```

更新したあとに必要な操作はありません。
デーモンは、自分の元になったバイナリを数秒ごとに確認しています。
バイナリが入れ替わったことに気づくと、新しいバイナリから app bundle を作り直し、自分を新しい版と入れ替えます ([ADR 0019](../adr/0019-macos-app-bundle.md))。
更新から入れ替えまでの遅れは、長くても数秒です。

入れ替えの瞬間に転送の途中だったリクエストは切れます。
標準ポートで待ち受けている場合、接続を保持しているのは launchd です。
そのため、入れ替えの最中に届いた接続は待たされるだけで、拒否されません。
割り当てた URL、手で結び付けたポート、承認の記録はディスクにあるため、入れ替えても変わりません。

何らかの理由で入れ替えが行われなかった場合は、`jiyu doctor` が「Daemon binary」の行で知らせます。
そのときは、`jiyu doctor --fix` か `jiyu daemon stop && jiyu daemon start` で手動で入れ替えてください。

インストールスクリプトで導入した場合は、`jiyu self-update` で更新します ([コマンド一覧](commands.md#jiyu-self-update))。
インストールスクリプトをもう一度実行しても、同じように更新できます。
その後は、Homebrew の場合と同じです。

jiyu が自分から外部のサーバーと通信するのは、`jiyu self-update` を実行したときだけです。
利用状況の送信や、更新の自動確認はしません。

`jiyu doctor` がクライアントに開かせる `https://jiyu-doctor.<tld>` も、環境変数にプロキシが設定されている場合にそのプロキシへは出ません。
起動するクライアントに、jiyu の TLD を除外リストに入れて渡すためです ([ADR 0026](../adr/0026-proxy-bypass-for-jiyus-tld.md))。
外に出る可能性があるのは、名前解決の問い合わせだけです。
TLD を置き換えていて resolver ファイルも無い場合、`jiyu-doctor.<tld>` の問い合わせは OS が設定している DNS サーバーへ届きます。

## 使うのをやめる

jiyu を使うのをやめるときは、次のコマンドを実行します。

```sh
jiyu uninstall
```

`jiyu uninstall` は、jiyu が手元の環境に加えたものをすべて元に戻します。
対象は、信頼ストアへの登録、標準ポートの設定、名前解決の補助設定、シェルの設定ファイルへの追記、自動起動の登録などです。
生成した鍵と証明書、承認の記録、保持している URL も取り除きます。

取り除くのに認可が必要な項目は、内容を示したうえで許可を求めます。
`/etc/resolver/localhost` の削除も特権が必要なため、ここで尋ねます。
jiyu が書いた内容と一致しないファイルは、ほかのツールのものか手を加えたものとみなして触りません。
`jiyu hosts add` で `/etc/hosts` に書き込んだ行も、同じく尋ねたうえで取り除き、ほかの行には触れません。

自分で書いた設定ファイル (`~/.config/jiyu`) だけは、既定で残します。
消すかどうかは、最後に尋ねます。
入れ直したときに、設定をそのまま使えるほうが普通だからです。

撤去したあとも、開発サーバーは導入する前と同じく、ポート番号付きの `localhost` で使うことができます。
起動コマンドには jiyu のための変更が何も無いため、プロジェクト側で戻す作業はありません。
リポジトリに `jiyu.toml` を置いていた場合も、それを残したことで jiyu の無い環境の動作が変わることはありません。
