# 同じネットワークの別の端末から開く

jiyu のプロキシは、既定では自分のマシンからの接続だけを受け付ける
同じネットワークの別の PC などから開きたいときは、[グローバル設定](configuration.md)で同一ネットワークへの公開を有効にする

## 公開用の URL

公開を有効にすると、割り当てた URL ごとに、ラベルをハイフンでつないだ `.local` の名前が加わる

```text
https://fix-cart.shop.localhost      -> https://fix-cart-shop.local
https://api.main.shop.localhost      -> https://api-main-shop.local
```

公開している間は、公開中であることと公開用の URL が `jiyu ls` と `jiyu doctor` に常に表示される
`jiyu ls` の各行にも公開用の URL が並ぶ
マシンの LAN 側のアドレスが変わっても、公開用の URL はそのまま使え、変わったことが `jiyu ls` に示される

## 別の端末で警告なしに開く

別の端末で証明書の警告を出さずに開くには、その端末に jiyu の Root CA を手で導入する
Root CA の証明書は `jiyu ca-cert` で取り出せ、秘密鍵は出力されない

```sh
jiyu ca-cert > jiyu-root-ca.pem
```

## 公開できない場合

OS の許可が得られないなどで `.local` の名前を使えない場合は、公開できないことと理由が示され、`jiyu doctor --fix` で許可の手順へ案内される
jiyu は、IP アドレスとポート番号を指定した URL での公開には切り替えない

## 前提とするネットワーク

自宅や社内など、信頼できるネットワークでの利用を前提とする
公衆 Wi-Fi 向けのアクセス制御は持たないため、そうしたネットワークでは公開を無効にしておく
