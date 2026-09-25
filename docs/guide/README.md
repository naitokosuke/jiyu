# jiyu 利用ガイド

jiyu は、手元で動いている開発サーバーを見つけ、ブランチとリポジトリの名前が付いた HTTPS の URL を自動で割り当てる常駐ツールである
このガイドは jiyu を使う人に向けて、導入から日々の使い方、困ったときの直し方までを述べる

jiyu は設計段階にあり、まだ配布していない
このガイドは[要件定義書](../requirements.md)が実現したときの使い方を述べる

## jiyu でできること

`~/src/shop` で `vp run dev` を打つと、開発サーバーは `https://main.shop.localhost` で開ける
Worktree を増やして `fix/cart` ブランチで同じコマンドを打てば、`https://fix-cart.shop.localhost` が加わる

```text
~/src/shop            (main)          -> https://main.shop.localhost
~/src/shop-fix-cart   (fix/cart)      -> https://fix-cart.shop.localhost
.../apps/api          (new-checkout)  -> https://api.new-checkout.shop.localhost
```

URL にポート番号は付かず、開発サーバーを何度起動し直しても同じ URL が返ってくる
証明書の警告は出ず、SSR のサーバー側から自分の URL を呼んでも証明書の検証で失敗しない
起動コマンドは何も変えず、jiyu のためのラッパーも使わない

## 読む順番

初めて使うときは、導入と普段の使い方の二つを読めば足りる

- [導入と撤去](getting-started.md)
- [URL の決まり方と受け取り方](urls.md)

必要になったときに読むものは次のとおりである

- [AI コーディングエージェントと使う](agents.md)
- [SSR と HTTPS クライアント](ssr.md)
- [フレームワークとの互換](frameworks.md)
- [状態の確かめ方と直し方](troubleshooting.md)
- [プロジェクト設定とチームでの利用](project-config.md)
- [変えられない CORS 許可リストと認証のリダイレクト先](cors-and-auth.md)
- [同じネットワークの別の端末から開く](lan.md)
- [設定ファイル](configuration.md)
- [Nix や dotfiles で設定を管理している場合](dotfiles.md)
- [コマンド一覧](commands.md)

## 動作環境

macOS と Linux で動く
Windows と WSL2 には対応しない
