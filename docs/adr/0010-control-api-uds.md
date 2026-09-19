# 制御 API を Unix ドメインソケットで公開する

## 状態

採用

## 文脈

UI を差し替え可能にするため、状態は常駐デーモンが一元的に保持し、API として公開する
この API はローカル専用で、同一マシンの他ユーザーからは触らせない

## 決定

HTTP と JSON を Unix ドメインソケット上で公開する
ソケットを置くディレクトリを 0700、ソケットを 0600 とし、接続元の UID を検証する
パスはパス長の制限内に収める

自動起動は、macOS が `~/Library/LaunchAgents` の plist を `launchctl bootstrap gui/$UID` でロードし、Linux が `systemctl --user enable` で登録する
いずれも sudo を要さない

単一のバイナリがデーモンと CLI クライアントを兼ね、サブコマンドで分岐する

## 根拠

TCP ポートで公開すると、同一マシンの他ユーザーから到達しうる
Unix ドメインソケットならファイルシステムの権限と UID の検証で送信元を絞れる

パス長の制限は macOS が 104 バイト、Linux が 108 バイトで、深いパスで超過する事故が知られている
置き場所は Linux が `$XDG_RUNTIME_DIR`、macOS は確立した慣習がないため短いパスを選ぶ

SMAppService は app bundle を前提とするため CLI からは使えない
Linux は開発機の graphical login であれば linger の設定は要らない

HTTP と JSON を Unix ドメインソケット上で提供する構成は axum が公式に例を用意している

## 帰結

macOS では、LaunchAgent は app bundle の中の実行ファイルをデーモンとして起動する（[ADR 0019](0019-macos-app-bundle.md)）

macOS 15 以降、LaunchAgent として起動したデーモンはローカルネットワーク許可を自動では得られない
127.0.0.1 への転送のみであれば LAN 通信に当たらず、許可は要らない
許可が要るのは同一ネットワークへの公開（拡張機能）だけであり、得られない場合は同一ネットワークへの公開を使えないことを示し、許可の手順へ誘導する（[ADR 0012](0012-lan-mdns.md)）

## 参照

[デーモン常駐](../tech-notes/daemon.md)
