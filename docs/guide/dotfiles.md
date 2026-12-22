# Nix や dotfiles で設定を管理している場合

このページは、home-manager、nix-darwin、chezmoi、GNU Stow などで設定ファイルを管理している人に向けたものです。
jiyu の設定を、その管理の中に収める方法を説明します。

jiyu が手元に置くファイルには、利用者が書くものと jiyu が書くものがあります。
管理ツールに載せるのは前者だけにして、後者は jiyu に任せてください。

## 管理ツールに載せるもの

次の二つは利用者が内容を決めるもので、dotfiles のリポジトリで管理してかまいません。

* グローバル設定 (`~/.config/jiyu/config.toml`)
* SSR 用の CA 環境変数のために、シェルの設定ファイルに加える一行

## 管理ツールに載せないもの

次のものは、jiyu が書き、jiyu が更新します。
管理ツールで固定すると、jiyu の書き込みと食い違うか、書き込みが失敗します。

* データディレクトリ (`~/.local/share/jiyu`)
  認証局の鍵と証明書、割り当てた URL の記録、通知のための `jiyu.app`、SSR 用のフックと証明書の束を置きます。
* 状態ディレクトリ (`~/.local/state/jiyu`)
  デーモンのログと制御用のソケット (`run/jiyu.sock`) を置きます。
* 自動起動の登録 (`~/Library/LaunchAgents/dev.jiyu.daemon.plist`)
  jiyu が標準ポートの受け渡しとバイナリの場所を書き込みます。
  `jiyu init` で自動起動を選んだときと、`jiyu doctor --fix` が自動起動の登録を直すときに書き直します。
  デーモンが標準ポートを取り直すときにも書き直します。

データディレクトリには、認証局の秘密鍵があります。
dotfiles のリポジトリにはコミットせず、ほかのマシンとも同期しないでください。
別のマシンでは、そのマシンで `jiyu init` を実行して新しい認証局を作ります。

home-manager の `launchd.agents` や nix-darwin の `launchd.user.agents` で、jiyu のデーモンを登録することもしないでください。
標準ポート 80 と 443 は、jiyu が書く LaunchAgent の定義を通して launchd から受け取っているためです。

## シェルの設定ファイルへの一行

`jiyu init` は、SSR のランタイムに jiyu の認証局を信頼させるため、シェルの設定ファイルに一行を加えます ([SSR と HTTPS クライアント](ssr.md))。
加える先は、シェルごとに次のとおりです。

* zsh は `~/.zshenv` (`ZDOTDIR` を設定していればその下)
* bash は `~/.bashrc`
* fish は `~/.config/fish/conf.d/jiyu.fish`

加える先のファイルがシンボリックリンクである場合、jiyu はそのファイルに書き込みません。
途中のディレクトリがシンボリックリンクである場合も同じです。
その代わりに、加えるべき一行を表示します。
`jiyu doctor --fix` を実行したときも同じです。

表示される一行は、たとえば次の形をしています。

```sh
[ -r '/Users/you/.local/share/jiyu/ssr/hook.zsh' ] && . '/Users/you/.local/share/jiyu/ssr/hook.zsh' # added by jiyu init (SSR CA variables)
```

末尾のコメントは消さずに残してください。
`jiyu doctor` は、このコメントがあるかどうかで、一行が加わっているかを確認します。

読み込むフックの本体 (`hook.zsh` など) は、jiyu のデーモンが起動のたびに書き直します。
そのため、一行を加えたあとは、jiyu を更新してもこの一行を書き換える必要はありません。

### home-manager

zsh では、`programs.zsh.envExtra` に加えます。
この一行は `.zshrc` ではなく `.zshenv` に入るため、AI コーディングエージェントが使う非対話のシェルにも効きます。

```nix
programs.zsh.envExtra = ''
  [ -r "$HOME/.local/share/jiyu/ssr/hook.zsh" ] && . "$HOME/.local/share/jiyu/ssr/hook.zsh" # added by jiyu init (SSR CA variables)
'';
```

bash では、`programs.bash.bashrcExtra` に加えます。

```nix
programs.bash.bashrcExtra = ''
  [ -r "$HOME/.local/share/jiyu/ssr/hook.bash" ] && . "$HOME/.local/share/jiyu/ssr/hook.bash" # added by jiyu init (SSR CA variables)
'';
```

fish では、jiyu が使う `conf.d` のファイルを home-manager で置きます。

```nix
xdg.configFile."fish/conf.d/jiyu.fish".text = ''
  test -r "$HOME/.local/share/jiyu/ssr/hook.fish"; and source "$HOME/.local/share/jiyu/ssr/hook.fish" # added by jiyu init (SSR CA variables)
'';
```

`XDG_DATA_HOME` を設定している場合は、`$HOME/.local/share` の部分がその値に変わります。
`jiyu init` が表示した一行をそのまま使えば、間違いはありません。

### chezmoi、GNU Stow、yadm など

管理しているリポジトリの側のファイルに、表示された一行を加えて反映してください。
chezmoi であれば、`chezmoi edit ~/.zshenv` で開くファイルがそれに当たります。

## グローバル設定

グローバル設定は、`~/.config/jiyu/config.toml` に置きます。
`XDG_CONFIG_HOME` を設定していれば、その下に置きます。
記述できる鍵は、[設定ファイル](configuration.md)で説明しています。

### home-manager

内容をそのまま記述する場合は、次のようにします。

```nix
xdg.configFile."jiyu/config.toml".text = ''
  open_in_browser = false

  [ignore]
  ports = [9229]
'';
```

Nix の値から生成する場合は、`pkgs.formats.toml` を使います。

```nix
xdg.configFile."jiyu/config.toml".source =
  (pkgs.formats.toml { }).generate "jiyu-config.toml" {
    open_in_browser = false;
    ignore.ports = [ 9229 ];
  };
```

デーモンは、設定ファイルが変わると読み直します。
home-manager が切り替えると、設定ファイルのリンク先が Nix ストアの別のファイルに変わります。
デーモンはそれを検知して、設定を読み直します。
待ち受けポートの変更を除いて、デーモンを起動し直す必要はありません。

鍵の綴りを誤ると、その鍵だけが読み飛ばされ、ほかの設定はそのまま効きます。
値の側が読めない場合は、デーモンは最後に読めた設定を使い続けます。
どちらの誤りも、`home-manager switch` のあとに `jiyu doctor` を実行すると確認できます。

## XDG の環境変数

jiyu は、`XDG_CONFIG_HOME`、`XDG_DATA_HOME`、`XDG_STATE_HOME` に従います。
ただし、制御用のソケットは、これらの変数にかかわらず `~/.local/state/jiyu/run/jiyu.sock` に置きます。
CLI とデーモンが、環境変数の違いにかかわらず同じ場所で落ち合うためです。
LaunchAgent はシェルの環境変数を引き継ぎません。
そのため、`jiyu init` はこれらの値を LaunchAgent の定義に書き写します。

これらの変数を後から変えた場合は、`jiyu init` を実行し直して、デーモンに新しい値を渡してください。
実行し直さないと、CLI とデーモンが別の場所の設定を読むことになります。

## Nix で jiyu を入れる場合

jiyu のデーモンは、`jiyu init` が作る `jiyu.app` の中にあるバイナリの複製として動きます。
デスクトップ通知を jiyu の名前で出すためです。
Nix で jiyu を更新するとバイナリのストアのパスは変わりますが、動いているデーモンは古い複製のままです。

デーモンは、自分の元になったバイナリを数秒ごとに確認しています。
バイナリが入れ替わると、デーモンは自分で新しい版に入れ替わります ([更新する](getting-started.md#更新する))。
ただし、確認しているのは、`jiyu init` や `jiyu daemon start` を実行したときのパスです。

`~/.nix-profile/bin/jiyu` のように、更新で向き先が変わる名前から実行していれば、そのまま追従します。
ストアのパスを直に実行した場合は、そのファイルが変わることはありません。
その場合は、更新のあとに `jiyu init` を実行し直して、複製を入れ替えてください。
