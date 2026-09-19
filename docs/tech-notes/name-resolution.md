# 名前解決

## `.localhost` のブラウザ内蔵解決

Chrome は 2015 年以降、`localhost` と任意の深さの `*.localhost` を OS リゾルバも hosts も見ずに loopback へハードコード解決する
`.localhost` 終端の名前が hosts を参照しないことは Chromium のトラッカーにも明記されている
Firefox は 84（2020-12）以降、同様にハードコード解決する
いずれも secure context として扱い、HTTP でも Service Worker などが使える
Edge など Chromium 派生ブラウザは解決実装を共有するため同挙動と推定できる
Safari はブラウザ内ハードコードを持たず、OS リゾルバに依存する

- https://codereview.chromium.org/938093003
- https://issues.chromium.org/issues/41175806
- https://bugzilla.mozilla.org/show_bug.cgi?id=1220810
- https://www.w3.org/TR/secure-contexts/

Chrome、Firefox、Safari の挙動は一次情報で確認できた
Edge を含む Chromium 派生ブラウザは実測しておらず、実装共有からの推定

## Safari の `*.localhost` secure context 扱い

WebKit は 2020-11 の変更（bug 219020）で、ホスト名が `localhost` に一致する場合に加え `.localhost` で終わる場合も potentially trustworthy と判定するようになった
現行 main でも SecurityOrigin.cpp の isLocalhostAddress が `.localhost` 終端を受理しており、`http://foo.localhost` は secure context となり Clipboard など secure context 限定 API を使える
ただし Safari の名前解決は OS リゾルバ依存のため、macOS 15 以前では secure context 以前に解決自体が失敗する
また loopback ホストへの HTTP での Secure cookie 設定や mixed content の扱いには不整合が残っており、bug 281149 は 2026-04 に再オープンされたままである

- https://github.com/WebKit/WebKit/commit/9ba559bfd313a45c51be46bcc4b2632ead15c043
- https://bugs.webkit.org/show_bug.cgi?id=219020
- https://bugs.webkit.org/show_bug.cgi?id=281149

trustworthy 判定のソースと導入コミットは確認できた
jiyu は HTTPS の URL だけを渡し、HTTP へのアクセスは HTTPS へリダイレクトするため、HTTP での secure context の扱いは jiyu の利用体験に影響しない

## macOS の OS レベル解決

macOS 26（Tahoe）で OS フレームワークが `*.localhost` を多段サブドメイン込みで loopback に合成するようになった
macOS 15（Sequoia）以前は合成せず、`getaddrinfo` 経由の curl、Node.js、Safari は解決に失敗する
本調査ではローカル実機（macOS 26.5.2）で `dscacheutil -q host -a name foo.bar.localhost` が `127.0.0.1` と `::1` を返すことを確認した
同じ実機で `curl -v http://foo.bar.localhost:9/` が `Host foo.bar.localhost:9 was resolved.`（IPv6 `::1`、IPv4 `127.0.0.1`）を表示し、`getaddrinfo` 経路での解決成功も直接確認した

- https://bugs.webkit.org/show_bug.cgi?id=160504

macOS 26 での OS 合成は dscacheutil と curl の実機実測で確認できた
macOS 27.0 でも、`/etc/resolver` なしで任意の深さの `*.localhost` が `::1` と `127.0.0.1` に解決されることを確認した（返る順序は呼び出し方によって異なる）（[実機検証の記録](verification-2026-09.md)）
上記リンクは macOS 15 以前で Safari が解決に失敗することの傍証で、OS 合成自体の出典ではない

## Linux の解決

systemd-resolved は `.localhost` で終わる名前をサブドメイン込みで 127.0.0.1 と ::1 に解決すると man page に明記されている
nss-myhostname も同様に補う
musl（Alpine）は localhost を特別扱いせず、hosts になければ DNS へ流れて失敗する
musl の解決経路はソース上も数値リテラル、hosts、DNS のみで、loopback を合成する経路がない
glibc 単体（systemd 系モジュールなし）も合成しない

- https://www.freedesktop.org/software/systemd/man/latest/systemd-resolved.service.html
- https://manpages.debian.org/unstable/libnss-myhostname/nss-myhostname.8.en.html
- https://git.musl-libc.org/cgit/musl/tree/src/network/lookup_name.c

systemd-resolved と nss-myhostname は man page、musl はソースで確認できた
glibc 単体は、NSS の解決がモジュール列に閉じ、loopback を合成するモジュールが既定構成にないことからの推定

## `/etc/resolver/localhost` と内蔵 DNS

macOS の `/etc/resolver/<domain>` はドメイン単位の supplemental resolver を定義でき、ポート指定も可能である
puma-dev はこれを使い、非特権ポートで自前 DNS を動かしている
ファイル作成は root を要するが一度きりで済む
macOS 26 では OS 合成が優先されるため `/etc/resolver/localhost` は不要になる見込みである
また macOS 26.3.1 では、非 IANA TLD（.test、.internal など）への resolver 定義が mDNSResponder に横取りされて機能しない退行が報告されている

macOS 15 以前での有効性は、puma-dev が `.test` などの resolver ファイルで長年運用してきた実績から、他 TLD と同様に機能すると推定できる
ただし `localhost` というドメイン名に限った運用実例は今回の調査では見つからず、mDNSResponder が localhost を特別扱いして resolver 定義を迂回する可能性は排除できない

- https://keith.github.io/xcode-man-pages/resolver.5.html
- https://gist.github.com/adamamyl/81b78eced40feae50eae7c4f3bec1f5a

resolver のポート指定と root 要件は確認できた
macOS 26.3.1 の退行は個人の検証記録（gist）にとどまり、Apple の一次情報は未確認
macOS 15 での `/etc/resolver/localhost` の有効性は推測にとどまる
jiyu は macOS 26 以降では `/etc/resolver/localhost` を設置せず、macOS 15 以前での扱いは[実装時に確認する事項](implementation-checks.md)に定める

## TLD 選定

`.localhost` は RFC 6761 がサブドメイン込みの loopback 解決を規定し、ブラウザとエコシステムが収斂している
dotnet/runtime も RFC 6761 準拠の `*.localhost` loopback 解決を .NET 11 マイルストーンの issue として追跡している
`.test` はブラウザ内蔵解決の対象外で全クライアントに DNS 設定が要り、secure context にもならない
`.local` は mDNS 予約と衝突する
実在 TLD は使わない
ローカル開発プロキシの hotel は、既定にしていた `.dev` が Google の gTLD になり Chrome の名前衝突エラーで既存 URL が壊れたため、既定を `.localhost` へ移行した経緯がある

- https://datatracker.ietf.org/doc/html/rfc6761
- https://github.com/dotnet/runtime/issues/118569
- https://github.com/typicode/hotel/issues/185

RFC 6761 の規定、dotnet/runtime の issue、hotel の経緯は一次情報で確認できた
.NET の対応は issue 段階で、リリースへの反映は未確定

## 多ラベル `.local` の mDNS 登録

mDNS のホスト名広告は単一ラベル（`foo.local`）が基本であるため、多ラベル名（`<branch>.<repo>.local` の形）を登録できるかをローカル実機（macOS 26.5.2）で実測した
`dns-sd -P` で `jiyutest.local`、`foo.bar.local`、`a.foo.bar.local` を順に広告したところ、3 例とも登録に成功した
いずれも `dns-sd -Q` が A レコードを返し、`dscacheutil` と `ping`（`getaddrinfo` 経路）でも 127.0.0.1 へ解決した
ラベル数による差は観測されず、多ラベル名は Bonjour で扱える

macOS と Bonjour での登録と自ホストからの解決は実機で確認できた
ただし広告した端末自身での解決であり、LAN 上の別端末（とくに iOS と Android）や Linux の Avahi が多ラベル名を扱えるかは実装によって異なりうる
そのため jiyu は、ラベルをハイフンでつないだ単一ラベルの名前だけを広告する（[ADR 0012](../adr/0012-lan-mdns.md)）
