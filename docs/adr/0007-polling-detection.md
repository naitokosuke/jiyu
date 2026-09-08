# 開発サーバーの検知を適応間隔のポーリングで行う

## 状態

採用

## 文脈

起動済みのプロセスを後から観測して URL を払い出す
LISTEN の開始をイベントとして受け取れれば、払い出しの遅延とアイドル時の負荷の両方で有利になる

## 決定

適応間隔のポーリングで LISTEN ポートを列挙する
間隔は固定せず、スキャンの所要時間に応じて伸縮させる

検知の対象は自ユーザーが所有するプロセスに限る

HTTP かどうかの判定は三段構えとする
プロセス名と既知ポートの denylist で先に除外し、次に接続後に相手が先に喋るかを受動的に待ち、沈黙したものにだけ HTTP のプローブを送る

## 根拠

非特権でのイベント駆動検知は、macOS も Linux も使えない
macOS の EndpointSecurity はエンタイトルメントを要し、Linux の eBPF は CAP_BPF を要し、sock_diag には通知の機構がない

VS Code の自動フォワードは、スキャン所要時間の移動平均の 20 倍を下限 2 秒で丸めた適応間隔を使っている

自ユーザーに限るのは非特権の制約とも一致する
macOS は sysctl 経由で全 LISTEN と PID を非 root で取れるが、作業ディレクトリの取得は libproc 経由で自ユーザーに限られる
Linux は `/proc/net/tcp` でポートと uid までは見えるが、inode から PID を引く fd スキャンが自ユーザーに限られ、他ユーザーはポートのみ可視で PID が分からない

生の TCP 接続だけでは HTTP と判別できない
SSH や MySQL のように接続後に相手が先に喋るプロトコルは受動観測で除外できるが、PostgreSQL や Redis は HTTP と同じく沈黙する
Redis は HTTP らしき入力を受けると `Possible SECURITY ATTACK detected` を記録して切断し、PostgreSQL も不正なパケットをログに残すため、プローブは最後に回す

## 帰結

起動から払い出しまでの遅延はポーリング間隔に律速される
他ユーザーのプロセスは対象外になる

Docker Desktop が公開するポートはユーザー所有の `com.docker.backend` が LISTEN するため検知には入るが、作業ディレクトリがプロジェクトと無関係で、コンテナとの対応付けには Docker Engine API の併用が要る

crate は、列挙とプロセス名に listeners、作業ディレクトリに sysinfo、Git 情報に gix を使う
netstat2 はプロセス名を返さず、libproc crate の作業ディレクトリ取得は macOS ビルドで未実装エラーを返す

## 参照

[ポート検知とプロセス特定](../tech-notes/port-detection.md)
