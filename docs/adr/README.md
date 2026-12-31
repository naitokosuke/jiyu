# `jiyu` アーキテクチャ決定記録

この階層には、jiyu がなぜその手段を選んだかを残します。
何を満たすかは [requirements.md](../requirements.md) が述べています。
要件の文面から技術的な選択とその根拠を切り離し、決定ごとに 1 ファイルとしています。

各記録は、文脈、決定、根拠、帰結の順で記述します。
根拠を裏付ける調査結果と出典は [技術ノート](../tech-notes/README.md) にあり、各記録の末尾から参照します。

断定するのは、実機または一次情報で確認した範囲に限ります。
実機でしか確かめられない事項については、結果がどちらであっても要件を満たす決定を先に定めます。
そのうえで、確かめる事項を [実装時に確認する事項](../tech-notes/implementation-checks.md) にまとめます。

## 記録

0036 と 0040 は欠番で、その番号の記録はありません。

* [純 Rust の単一バイナリで実装する](0001-pure-rust-single-binary.md)
* [既定 TLD に `.localhost` を使う](0002-default-tld-localhost.md)
* [名前解決を OS とブラウザの組み込み解決に委ねる](0003-name-resolution.md)
* [SNI ごとに完全一致のリーフ証明書を発行する](0004-certificate-issuance.md)
* [信頼ストアへの登録を OS の標準経路へ委譲し、失敗を縮退として扱う](0005-trust-store-registration.md)
* [標準ポートで待ち受け、使えないときもアクセスする URL にポート番号を載せない](0006-standard-ports.md)
* [開発サーバーの検知を適応間隔のポーリングで行う](0007-polling-detection.md)
* [統一 Origin を予約ポートの占有とヘッダーの双方向変換で実現する](0008-unified-origin.md)
* [SSR ランタイムの CA 信頼をシェルのフックで設定する](0009-ssr-ca-env.md)
* [制御 API を Unix ドメインソケットで公開する](0010-control-api-uds.md)
* [設定ファイルの形式に TOML と JSON を採る](0011-config-formats.md)
* [同一ネットワークへの公開を単一ラベルの `.local` 名の mDNS 登録で実現する](0012-lan-mdns.md)
* [外部 API のインターセプトを jiyu が起動する専用のブラウザの中だけで行う](0013-browser-scoped-proxy-intercept.md)
* [フレームワーク互換をフレームワークごとの個別検証で担保する](0014-framework-compat.md)
* [Root CA の効力を名前制約つきの中間 CA で jiyu の名前に限定する](0015-ca-name-constraints.md)
* [プロジェクトの承認を設定ファイルの内容と結び付けて記録する](0016-project-approval.md)
* [割り当てる名前を作業ディレクトリ、ブランチ、リポジトリの順に組み立て、停止後も保持する](0017-url-naming.md)
* [URL を知らせるのは初回の割り当てに限り、ブラウザを前面に出さずに開く](0018-first-assignment-notice.md)
* [macOS では jiyu init で最小の app bundle を生成し、通知の送信元とする](0019-macos-app-bundle.md)
* [統一 Origin へ戻る認証の応答を、state の対応表でログインを始めた Worktree へ転送する](0020-auth-redirect-routing.md)
* [開発サーバーの候補を、jiyu init で決めたコードの置き場の中に限る](0021-code-roots.md)
* [開発サーバーを、明示、登録、推測の順に見分ける](0022-dev-server-identification.md)
* [登録したコマンドで起動したものだけを開発サーバーとし、定番のコマンドは preset として最初から登録しておく](0023-registered-dev-commands.md)
* [見分けられない開発サーバーのために、ポートと作業場所を手で結び付けられるようにする](0024-registered-ports.md)
* [自分の名前を書き換える開発サーバーのために、`jiyu run` の印をプロセスの外にも残す](0025-run-marks-outside-the-process.md)
* [プロキシの除外リストに jiyu の TLD を加える](0026-proxy-bypass-for-jiyus-tld.md)
* [`jiyu run` が起動する開発サーバーに、割り当てる名前を環境変数で伝える](0027-run-tells-the-assigned-name.md)
* [検知の無視リストのパターンを、`jiyu ls --all` が示すコマンドラインの一部として書く](0028-ignore-patterns.md)
* [信頼ストアへの登録を試みない設定を、書いてある間だけ利用者の選択として扱う](0029-skip-trust-store-registration.md)
* [Docker が公開したポートは、全体の設定ではなく、ポートの結び付けで対象にする](0030-docker-ports-by-tie.md)
* [承認の記録を、Worktree が共有する Git ディレクトリと内容のハッシュで引き、端末の前の利用者だけが承認する](0031-approval-record.md)
* [TLD の差し替えを、その TLD を証明できる CA ができたときに効かせる](0032-switching-the-tld.md)
* [予約ポートの取得は、同意した使用元に終了を求め、空いてから確保する](0033-taking-a-reserved-port.md)
* [同一ネットワークへの公開の名前を、この端末が信頼しない専用の CA で証明する](0034-network-ca.md)
* [統一 Origin の変換を、承認済みのプロジェクト設定が挙げたパスへの要求に限って行う](0035-unified-origin-conversion.md)
* [CORS の拒否を、jiyu を通った要求と応答のヘッダーから推定する](0037-cors-diagnosis.md)
* [承認済みのプロジェクト設定による Origin の書き換えと CORS の許可ヘッダーの付与を、`jiyu cors` と同じ API の単位で効かせる](0038-approved-rewrite.md)
* [専用のブラウザを Chromium 系に限り、起動時の引数だけでプロキシとインターセプト用の CA を与える](0039-chromium-profile-for-interception.md)
* [承認済みのプロジェクト設定が挙げたパスへの要求を、開発サーバーの代わりに jiyu が設定の URL へ転送する](0041-path-forward.md)
* [インターセプトの待ち受けを縮退の表に載せ、空けば尋ねずに取り直す](0042-interception-port-as-a-degradation.md)
* [中間 CA の鍵を Secure Enclave の中で作り、包まれた形だけを保存する](0043-ca-key-in-secure-enclave.md)
* [並行する手順を、小さな範囲のすべての順序で確かめる](0044-exploring-interleavings.md)
* [TLS の鍵交換に X25519MLKEM768 を最初に選び、暗号の実装を aws-lc-rs に揃える](0045-post-quantum-key-exchange.md)
* [`jiyu self-update` は、最新のリリースを SHA-256 で照合してから、バイナリを同じ場所で置き換える](0046-self-update.md)
* [待ち受けごとに同時に受け持つ接続の数を限り、超えた接続は空きが出るまで待たせる](0047-bounding-what-clients-hold.md)
* [TLS の設定を rustls の安全な既定値に揃え、中間 CA の用途を TLS のサーバー認証に限る](0048-tls-settings.md)
* [Linux では、jiyu が持つ自分の複製に cap_net_bind_service を付け、systemd の利用者のサービスとして動かす](0049-linux-standard-ports.md)
* [`jiyu self-update` は、リリースの Sigstore bundle を手元で検証し、リリース用のワークフローがそのタグからビルドしたアーカイブだけを入れる](0050-self-update-keyless-signing.md)
