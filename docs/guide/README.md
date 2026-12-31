# jiyu 利用ガイド

jiyu は、手元で動いている開発サーバーを見つけ、HTTPS の URL を自動で割り当てる常駐ツールです。
割り当てる URL には、ブランチとリポジトリの名前が付きます。
このガイドは jiyu を使う人に向けて、導入から日々の使い方、困ったときの直し方までを説明します。

jiyu は実験的なプロジェクトで、完成するまで配布を止めています。
試すときは、ソースからビルドしてください ([導入と撤去](getting-started.md))。
要件にあってまだ実装していないものは、それを説明する箇所でそのことを断っています。

## jiyu でできること

`~/src/shop` で `vp run dev` を実行すると、その開発サーバーを `https://main.shop.localhost` で開くことができます。
Worktree を増やして `fix/cart` ブランチで同じコマンドを実行すると、`https://fix-cart.shop.localhost` が加わります。

```text
~/src/shop            (main)          -> https://main.shop.localhost
~/src/shop-fix-cart   (fix/cart)      -> https://fix-cart.shop.localhost
.../apps/api          (new-checkout)  -> https://api.new-checkout.shop.localhost
```

URL にポート番号は付かず、開発サーバーを何度起動し直しても同じ URL が返ってきます。
証明書の警告は出ません。
SSR のサーバー側から自分の URL を呼んでも、証明書の検証で失敗しません。
起動コマンドは何も変えず、jiyu のためのラッパーも使いません。

## 読む順番

初めて使うときは、次の二つを読めば十分です。
導入の手順と、普段の使い方を説明しています。

* [導入と撤去](getting-started.md)
* [URL の決まり方と受け取り方](urls.md)

次のページは、必要になったときに読んでください。

* [AI コーディングエージェントと使う](agents.md)
* [SSR と HTTPS クライアント](ssr.md)
* [フレームワークとの互換](frameworks.md)
* [状態の確かめ方と直し方](troubleshooting.md)
* [プロジェクト設定とチームでの利用](project-config.md)
* [変えられない CORS 許可リストと認証のリダイレクト先](cors-and-auth.md)
* [同じネットワークの別の端末から開く](lan.md)
* [設定ファイル](configuration.md)
* [Nix や dotfiles で設定を管理している場合](dotfiles.md)
* [コマンド一覧](commands.md)

## 動作環境

jiyu が URL を割り当てるのは、macOS 26 以降と、systemd の利用者のサービスがある Linux です。
Linux の経路は仮想マシンで確かめたもので、実機ではまだ確かめておらず、信頼ストアへの登録、名前解決の補助設定、通知は Linux では使えません ([導入と撤去](getting-started.md#動く環境))。
Windows と WSL2 には対応していません。
