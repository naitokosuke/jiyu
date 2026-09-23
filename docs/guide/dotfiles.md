# Nix や dotfiles で設定を管理している場合

home-manager、nix-darwin、chezmoi、GNU Stow などで設定ファイルを管理している人に向けて、jiyu の設定をその管理の中に収める方法を述べる

jiyu が手元に置くファイルは、利用者が書くものと jiyu が書くものに分かれる
管理ツールに載せるのは前者だけにし、後者は jiyu に任せる

## 管理ツールに載せるもの

次の二つは利用者が内容を決めるもので、dotfiles のリポジトリで管理してよい

- グローバル設定（`~/.config/jiyu/config.toml`）
- シェルの設定ファイルに加える一行（SSR 用の CA 環境変数のため）

## 管理ツールに載せないもの

次のものは jiyu が書き、jiyu が更新する
管理ツールで固定すると、jiyu の書き込みと食い違うか、書き込みが失敗する

- データディレクトリ（`~/.local/share/jiyu`）
  認証局の鍵と証明書、割り当てた URL の記録、通知のための `jiyu.app`、SSR 用のフックと証明書の束を置く
- 状態ディレクトリ（`~/.local/state/jiyu`）
  デーモンのログと制御用のソケットを置く
- 自動起動の登録（`~/Library/LaunchAgents/dev.jiyu.daemon.plist`）
  jiyu が標準ポートの受け渡しとバイナリの場所を書き込み、`jiyu init` と `jiyu doctor --fix` のたびに書き直す

データディレクトリには認証局の秘密鍵がある
dotfiles のリポジトリにはコミットせず、ほかのマシンとも同期しない
別のマシンでは、そのマシンで `jiyu init` を実行して新しい認証局を作る

home-manager の `launchd.agents` や nix-darwin の `launchd.user.agents` で jiyu のデーモンを登録することもしない
標準ポート 80 と 443 は、jiyu が書く LaunchAgent の定義を通して launchd から受け取っているためである

## シェルの設定ファイルへの一行

`jiyu init` は、SSR のランタイムに jiyu の認証局を信頼させるため、シェルの設定ファイルに一行を加える（[SSR と HTTPS クライアント](ssr.md)）
加える先は、zsh が `~/.zshenv`（`ZDOTDIR` を設定していればその下）、bash が `~/.bashrc`、fish が `~/.config/fish/conf.d/jiyu.fish` である

加える先のファイルがシンボリックリンクであるか、途中のディレクトリがシンボリックリンクである場合、jiyu は書き込まない
その代わりに、加えるべき一行を表示する
`jiyu doctor --fix` を実行したときも同じである

表示される一行は、たとえば次の形をしている

```sh
[ -r '/Users/you/.local/share/jiyu/ssr/hook.zsh' ] && . '/Users/you/.local/share/jiyu/ssr/hook.zsh' # added by jiyu init (SSR CA variables)
```

末尾のコメントは消さずに残す
`jiyu doctor` は、このコメントがあるかどうかで一行が加わっているかを確かめる

読み込むフックの本体（`hook.zsh` など）は、jiyu のデーモンが起動のたびに書き直す
一行を加えたあとは、jiyu を更新してもこの一行を書き換える必要はない

### home-manager

zsh は `programs.zsh.envExtra` に加える
`.zshrc` ではなく `.zshenv` に入るため、AI コーディングエージェントが使う非対話のシェルにも効く

```nix
programs.zsh.envExtra = ''
  [ -r "$HOME/.local/share/jiyu/ssr/hook.zsh" ] && . "$HOME/.local/share/jiyu/ssr/hook.zsh" # added by jiyu init (SSR CA variables)
'';
```

bash は `programs.bash.bashrcExtra` に加える

```nix
programs.bash.bashrcExtra = ''
  [ -r "$HOME/.local/share/jiyu/ssr/hook.bash" ] && . "$HOME/.local/share/jiyu/ssr/hook.bash" # added by jiyu init (SSR CA variables)
'';
```

fish は、jiyu が使う `conf.d` のファイルを home-manager で置く

```nix
xdg.configFile."fish/conf.d/jiyu.fish".text = ''
  test -r "$HOME/.local/share/jiyu/ssr/hook.fish"; and source "$HOME/.local/share/jiyu/ssr/hook.fish" # added by jiyu init (SSR CA variables)
'';
```

`XDG_DATA_HOME` を設定している場合は、`$HOME/.local/share` の部分がその値に変わる
`jiyu init` が表示した一行をそのまま使えば間違いがない

### chezmoi、GNU Stow、yadm など

管理しているリポジトリの側のファイル（chezmoi であれば `chezmoi edit ~/.zshenv` で開くファイル）に、表示された一行を加えて反映する

## グローバル設定

グローバル設定は `~/.config/jiyu/config.toml` に置く（`XDG_CONFIG_HOME` を設定していればその下）
書ける鍵は[設定ファイル](configuration.md)にある

### home-manager

内容をそのまま書く場合は次のようにする

```nix
xdg.configFile."jiyu/config.toml".text = ''
  open_in_browser = false

  [ignore]
  ports = [9229]
'';
```

Nix の値から生成する場合は `pkgs.formats.toml` を使う

```nix
xdg.configFile."jiyu/config.toml".source =
  (pkgs.formats.toml { }).generate "jiyu-config.toml" {
    open_in_browser = false;
    ignore.ports = [ 9229 ];
  };
```

デーモンは設定ファイルが変わると読み直す
home-manager が切り替えると、設定ファイルのリンク先が Nix ストアの別のファイルに変わり、デーモンはそれを検知して読み直す
デーモンを起動し直す必要はない（待ち受けポートの変更を除く）

鍵の綴りを誤ると、その鍵だけが読み飛ばされ、ほかの設定はそのまま効く
値の側が読めない場合は、デーモンは最後に読めた設定を使い続ける
どちらも `home-manager switch` のあとに `jiyu doctor` を実行すると分かる

## XDG の環境変数

jiyu は `XDG_CONFIG_HOME`、`XDG_DATA_HOME`、`XDG_STATE_HOME` に従う
LaunchAgent はシェルの環境変数を引き継がないため、`jiyu init` はこれらの値を LaunchAgent の定義に書き写す

これらの変数を後から変えた場合は、`jiyu init` を実行し直してデーモンに新しい値を渡す
変えたまま実行し直さないと、CLI とデーモンが別の場所の設定を読むことになる

## Nix で jiyu を入れる場合

jiyu のデーモンは、`jiyu init` が作る `jiyu.app` の中のバイナリの複製として動く（デスクトップ通知を jiyu の名前で出すため）
Nix で jiyu を更新するとバイナリのストアのパスは変わるが、動いているデーモンは古い複製のままである

デーモンは自分が作られたバイナリを数秒ごとに見ており、入れ替わると自分で新しい版に入れ替わる（[更新する](getting-started.md#更新する)）
ただし見ているのは `jiyu init` や `jiyu daemon start` を実行したときのパスである
`~/.nix-profile/bin/jiyu` のように更新で向き先が変わる名前から実行していれば、そのまま追従する
ストアのパスを直に実行した場合は、そのファイルが変わることはないため、更新のあとに `jiyu init` を実行し直して複製を入れ替える
