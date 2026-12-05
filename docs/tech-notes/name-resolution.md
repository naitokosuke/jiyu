# 名前解決

## `.localhost` のブラウザ内蔵解決

Chrome と Firefox は、`.localhost` の名前を OS を通さずにブラウザ内で loopback へ解決します。
Chrome は 2015 年以降、`localhost` と任意の深さの `*.localhost` を、OS のリゾルバも hosts も見ずに loopback へハードコードで解決します。
`.localhost` で終わる名前が hosts を参照しないことは、Chromium のトラッカーにも明記されています。
Firefox も 84 (2020-12) 以降、同様にハードコードで解決します。
どちらもこれらの名前を secure context として扱うため、HTTP でも Service Worker などを使用できます。

Edge などの Chromium 派生ブラウザは、解決の実装を共有しているため、同じ挙動だと推定できます。
Safari はブラウザ内のハードコードを持たず、OS のリゾルバに依存します。

* https://codereview.chromium.org/938093003
* https://issues.chromium.org/issues/41175806
* https://bugzilla.mozilla.org/show_bug.cgi?id=1220810
* https://www.w3.org/TR/secure-contexts/

Chrome、Firefox、Safari の挙動は、一次情報で「確認できた」です。
Edge を含む Chromium 派生ブラウザは実測しておらず、実装の共有からの推定です。

## Safari の `*.localhost` secure context 扱い

WebKit は 2020-11 の変更 (bug 219020) から、ホスト名が `.localhost` で終わる場合も potentially trustworthy と判定するようになりました。
それ以前は、ホスト名が `localhost` に一致する場合だけが対象でした。
現行の main でも、SecurityOrigin.cpp の isLocalhostAddress が `.localhost` で終わる名前を受理しています。
そのため `http://foo.localhost` は secure context となり、Clipboard などの secure context に限定された API を使用できます。

ただし、Safari の名前解決は OS のリゾルバに依存します。
そのため macOS 15 以前では、secure context かどうか以前に、名前の解決自体が失敗します。
また、loopback のホストへ HTTP で Secure cookie を設定する場合や、mixed content の扱いには不整合が残っています。
bug 281149 は、2026-04 に再オープンされたままです。

* https://github.com/WebKit/WebKit/commit/9ba559bfd313a45c51be46bcc4b2632ead15c043
* https://bugs.webkit.org/show_bug.cgi?id=219020
* https://bugs.webkit.org/show_bug.cgi?id=281149

trustworthy の判定のソースと、それを導入したコミットは「確認できた」です。
jiyu は HTTPS の URL だけを渡し、HTTP へのアクセスは HTTPS へリダイレクトします。
そのため、HTTP での secure context の扱いは jiyu の利用体験に影響しません。

## macOS の OS レベル解決

macOS 26 (Tahoe) から、OS のフレームワークが多段のサブドメインを含む `*.localhost` を loopback に合成するようになりました。
macOS 15 (Sequoia) 以前は合成しないため、`getaddrinfo` を通す curl、Node.js、Safari は解決に失敗します。

本調査では、ローカル実機 (macOS 26.5.2) で `dscacheutil -q host -a name foo.bar.localhost` が `127.0.0.1` と `::1` を返すことを確認しました。
同じ実機で、`curl -v http://foo.bar.localhost:9/` が `Host foo.bar.localhost:9 was resolved.` (IPv6 `::1`、IPv4 `127.0.0.1`) を表示しました。
これにより、`getaddrinfo` の経路での解決の成功も直接確認できました。

* https://bugs.webkit.org/show_bug.cgi?id=160504

macOS 26 での OS の合成は、dscacheutil と curl の実機での実測で「確認できた」です。
macOS 27.0 でも、`/etc/resolver` 無しで任意の深さの `*.localhost` が `::1` と `127.0.0.1` に解決されることを確認しました ([実機検証の記録](verification-2026-09.md))。
返る順序は、呼び出し方によって異なります。
上記のリンクは macOS 15 以前で Safari が解決に失敗することの傍証で、OS の合成自体の出典ではありません。

## Linux の解決

Linux で `.localhost` を loopback に合成するかは、名前解決の実装によって異なります。
systemd-resolved は、`.localhost` で終わる名前をサブドメインも含めて 127.0.0.1 と ::1 に解決すると、man page に明記しています。
nss-myhostname も、同様に補います。

musl (Alpine) は localhost を特別扱いしないため、hosts に無ければ DNS へ問い合わせて失敗します。
musl の解決の経路はソース上も数値リテラル、hosts、DNS だけで、loopback を合成する経路がありません。
glibc 単体 (systemd 系のモジュール無し) も合成しません。

* https://www.freedesktop.org/software/systemd/man/latest/systemd-resolved.service.html
* https://manpages.debian.org/unstable/libnss-myhostname/nss-myhostname.8.en.html
* https://git.musl-libc.org/cgit/musl/tree/src/network/lookup_name.c

systemd-resolved と nss-myhostname は man page で、musl はソースで「確認できた」です。
glibc 単体については推定です。
NSS の解決はモジュールの列に閉じており、loopback を合成するモジュールが既定の構成に無いことから推定しました。

## `/etc/resolver/localhost` と内蔵 DNS

macOS の `/etc/resolver/<domain>` では、ドメイン単位の supplemental resolver を定義でき、ポートも指定できます。
puma-dev はこれを使用し、非特権のポートで自前の DNS を動かしています。
ファイルの作成には root が必要ですが、一度で済みます。

macOS 26 では OS の合成が優先されるため、`/etc/resolver/localhost` は不要になる見込みです。
また macOS 26.3.1 では、非 IANA の TLD (.test、.internal など) への resolver の定義が mDNSResponder に横取りされ、機能しない退行が報告されています。

macOS 15 以前でも、`/etc/resolver/localhost` は他の TLD と同様に機能すると推定できます。
puma-dev が `.test` などの resolver ファイルで長年運用してきた実績があるためです。
ただし、`localhost` というドメイン名に限った運用の実例は、今回の調査では見つかりませんでした。
mDNSResponder が localhost を特別扱いして resolver の定義を迂回する可能性は、排除できません。

* https://keith.github.io/xcode-man-pages/resolver.5.html
* https://gist.github.com/adamamyl/81b78eced40feae50eae7c4f3bec1f5a

resolver のポート指定と root の要件は「確認できた」です。
macOS 26.3.1 の退行は個人の検証記録 (gist) にとどまり、Apple の一次情報は確認していません。
macOS 15 での `/etc/resolver/localhost` の有効性は「推測」にとどまります。
jiyu は macOS 26 以降では `/etc/resolver/localhost` を設置しません。
macOS 15 以前での扱いは、[実装時に確認する事項](implementation-checks.md)に定めています。

## TLD 選定

jiyu が使用する TLD には `.localhost` が適しています。
`.localhost` は、RFC 6761 がサブドメインを含めて loopback に解決することを規定しており、ブラウザとエコシステムもこれに収斂しています。
dotnet/runtime も、RFC 6761 に準拠した `*.localhost` の loopback 解決を、.NET 11 のマイルストーンの issue として追跡しています。

他の TLD には、それぞれ問題があります。

* `.test` はブラウザの内蔵解決の対象外で、すべてのクライアントに DNS の設定が必要です。secure context にもなりません。
* `.local` は、mDNS の予約と衝突します。
* 実在する TLD は使用しません。

ローカル開発プロキシの hotel には、既定を `.dev` から `.localhost` へ移行した経緯があります。
`.dev` が Google の gTLD になり、Chrome の名前衝突のエラーで既存の URL が壊れたためです。

* https://datatracker.ietf.org/doc/html/rfc6761
* https://github.com/dotnet/runtime/issues/118569
* https://github.com/typicode/hotel/issues/185

RFC 6761 の規定、dotnet/runtime の issue、hotel の経緯は、一次情報で「確認できた」です。
.NET の対応は issue の段階で、リリースに反映されるかは確定していません。

## 多ラベル `.local` の mDNS 登録

mDNS のホスト名の広告は、単一ラベル (`foo.local`) が基本です。
そこで、多ラベルの名前 (`<branch>.<repo>.local` の形) を登録できるかを、ローカル実機 (macOS 26.5.2) で実測しました。

`dns-sd -P` で `jiyutest.local`、`foo.bar.local`、`a.foo.bar.local` を順に広告したところ、3 例とも登録に成功しました。
いずれも `dns-sd -Q` が A レコードを返し、`dscacheutil` と `ping` (`getaddrinfo` の経路) でも 127.0.0.1 へ解決しました。
ラベルの数による違いは観測されず、多ラベルの名前は Bonjour で扱えます。

macOS と Bonjour での登録と、自ホストからの解決は、実機で「確認できた」です。
ただし、これは広告した端末自身での解決です。
LAN 上の別の端末 (とくに iOS と Android) や Linux の Avahi が多ラベルの名前を扱えるかは、実装によって異なる可能性があります。
そのため jiyu は、ラベルをハイフンでつないだ単一ラベルの名前だけを広告します ([ADR 0012](../adr/0012-lan-mdns.md))。
