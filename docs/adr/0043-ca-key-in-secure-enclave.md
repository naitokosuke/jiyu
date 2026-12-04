# 中間 CA の鍵を Secure Enclave の中で作り、包まれた形だけを保存する

## 状態

採用（[ADR 0015](0015-ca-name-constraints.md) を補う）

## 文脈

Root CA の鍵は中間 CA に署名した直後に捨てているが、中間 CA の鍵はデータディレクトリにファイルとして置き、10 年有効だった
権限は所有者だけが読める 0600 でも、同じ利用者で動くプロセス（npm の postinstall や、乗っ取られた開発用の依存）はすべて読める
読んだ鍵は、このマシンの外でも、jiyu を消したあとでも、名前制約の範囲で使い続けられる
名前制約のない `jiyu browser` 用の CA（[ADR 0039](0039-chromium-profile-for-interception.md)）の鍵も、同じ置き方だった

先行実装の potonashi は署名を別プロセスに任せてこれを解いたが、sudo で常駐しない jiyu は同じ形を取れない（[potonashi から取り込むもの](../design/potonashi-review.md)）
キーチェーンに預ける形は、アクセス制御がコード署名に結び付く
jiyu は ad hoc 署名（[ADR 0019](0019-macos-app-bundle.md)）のため、ビルドのたびに署名が変わり、更新のたびに許可を求めることになる
Secure Enclave の鍵をキーチェーンに残すには、プロビジョニングプロファイルを要する entitlement が要る

## 決定

中間 CA の鍵は Secure Enclave の中で作る
鍵は外へ出ず、Secure Enclave が自分の鍵で包んだもの（CryptoKit の `dataRepresentation` と同じもの）だけを `intermediate.enclave` に 0600 で保存する
包んだものを開けるのはこのマシンの Secure Enclave だけで、キーチェーンにも entitlement にも依らない
署名のたびに利用者の操作は求めない。デーモンは誰もいないときにもリーフを発行するためである

三つの CA（このマシンの CA、同一ネットワーク用の CA、`jiyu browser` 用の CA）のすべてに適用する

Secure Enclave が使えない環境（Linux、T2 チップのない Intel の Mac、Secure Enclave が答えないセッション）では、これまでどおり `intermediate.key` に置き、そのことをログに残す
すでに `intermediate.key` を持つ CA はそのまま読み込める。移すには `jiyu trust --renew` で CA を作り直す

署名のアルゴリズムは ECDSA P-256 と SHA-256 のままとする

## 根拠

守れるのは鍵の持ち出しである
盗んだファイルはほかのマシンでは使えず、jiyu を消して CA を外せば、ファイルが残っていても何にも使えない
一方で、このマシンで同じ利用者として動いている間のプロセスは、ファイルを読んで Secure Enclave に署名を頼める
これを防ぐには署名ごとの Touch ID か別の利用者で動く署名役が要り、前者はデーモンの動作と、後者は sudo なしで常駐するという決定と両立しない
そのプロセスは、もともと利用者のファイルと Cookie を読めるため、残る範囲は受け入れる

アルゴリズムを変えないのは、ほかに選べるものがないためである
Secure Enclave が扱えるのは P-256 だけである
RSA は使っておらず、Ed25519 の証明書は Chrome が受け付けない
ML-DSA などの耐量子署名は、ブラウザが証明書の連鎖として受け付けない
量子計算機による署名の偽造は、偽造できる計算機ができたときに鍵を作り直せば防げ、記録して後から解く攻撃が当てはまる鍵交換とは事情が違う

Secure Enclave での署名は一回 5 ミリ秒ほどかかる
リーフは名前ごとに 7 日使い回し、割り当てのない名前は 10 秒に 30 枚までのため、ハンドシェイクの遅れはそのときだけにとどまる

## 帰結

Apple Silicon と T2 チップの Mac では、新しく作る CA の鍵がファイルとして読めなくなる
データディレクトリをバックアップから別のマシンへ戻すと、CA を読み込めない。そのマシンで `jiyu trust --renew` を実行して作り直す
同じマシンでも、Secure Enclave を初期化する操作（macOS の再インストールなど）のあとは同じく作り直しになる
