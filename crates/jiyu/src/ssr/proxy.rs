//! Keeping jiyu's own names out of a proxy configured in the environment
//! (ADR 0026).
//!
//! A company laptop carries `HTTPS_PROXY` in a startup file, set once and
//! forgotten. A client that reads it sends `https://<name>.localhost` to
//! the proxy, which has never heard of the name, so the dev server is not
//! reached at all — and the message names an address the user never meant
//! to connect to.
//!
//! Measured on macOS 27 against a proxy address with nothing listening on
//! it, asking `https://jiyu-doctor.localhost`:
//!
//! - `HTTPS_PROXY` or `https_proxy`: curl 8.7.1, Bun 1.4.2 and Python
//!   3.9.6 all failed to connect. Node 26.9.0 ignored it.
//! - `ALL_PROXY` or `all_proxy`: only curl did.
//! - `HTTP_PROXY` alone: none did, because jiyu's URLs are https.
//! - Ruby 2.6.10 never did: `URI#find_proxy` resolves the host first and
//!   returns no proxy for a loopback address.
//!
//! One entry in the bypass list, `.<tld>`, puts all of them back. It
//! cannot change the result for any name but jiyu's, which is the same
//! argument ADR 0015 makes for setting the adding CA variables
//! everywhere, so jiyu adds it where it already sets those variables and
//! nowhere else: the shell hook, `jiyu run`, and `jiyu ca-env`. A client
//! started outside all three keeps the environment it was given, and
//! `jiyu doctor` names the proxy as the reason it cannot reach jiyu.

/// The variables that decide an https URL, in the order they are read.
///
/// `HTTP_PROXY` and `http_proxy` are not here: jiyu's URLs are https, and
/// setting either of them alone left every client reaching jiyu.
pub const PROXY: [&str; 4] = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];

/// The variables holding the names that skip the proxy.
///
/// Both spellings are written, never one. curl, Bun and Python each honour
/// either, but a client that happened to read the spelling jiyu left alone
/// would see a list without jiyu's TLD in it — and, worse, one jiyu had
/// not added the user's own exceptions to.
pub const BYPASS: [&str; 2] = ["NO_PROXY", "no_proxy"];

/// jiyu's entry in the bypass list.
///
/// The leading dot is the narrow form: curl matches it as a suffix, so it
/// covers `<name>.localhost` and leaves bare `localhost` alone, while
/// Python strips the dot and matches both. Measured: with it set, curl,
/// Bun and Python all reached jiyu through a `HTTPS_PROXY` pointed at a
/// closed port.
pub fn entry(tld: &str) -> String {
    format!(".{tld}")
}

#[derive(Debug, PartialEq, Eq)]
pub struct Proxy {
    pub variable: &'static str,
    pub address: String,
}

/// The proxy this process's environment sends jiyu's names to, if any.
///
/// `None` also when a proxy is configured and jiyu's TLD already skips it,
/// because then there is nothing between the clients and jiyu to report.
pub fn in_the_way(tld: &str) -> Option<Proxy> {
    found(|name| std::env::var(name).ok(), tld)
}

pub fn bypass_here(tld: &str) -> Option<String> {
    bypass(listed_here(|name| std::env::var(name).ok()).as_deref(), tld)
}

/// `read` stands in for the environment so that the rules below can be
/// tested without one. Reading it in a test is what made the `Clients`
/// check pass on macOS and fail in CI (#162), and this module is about
/// environment variables, so the same mistake is one line away.
fn found(read: impl Fn(&str) -> Option<String>, tld: &str) -> Option<Proxy> {
    let (variable, address) = PROXY
        .into_iter()
        .find_map(|name| read(name).filter(|v| !v.is_empty()).map(|v| (name, v)))?;
    let listed = listed_here(&read);
    (!covered(listed.as_deref(), tld)).then_some(Proxy { variable, address })
}

fn listed_here(read: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut lists: Vec<String> = BYPASS
        .into_iter()
        .filter_map(|name| read(name).filter(|v| !v.is_empty()))
        .collect();
    lists.dedup();
    (!lists.is_empty()).then(|| lists.join(","))
}

/// Whether `list` already lets jiyu's names past the proxy.
///
/// Measured against a `HTTPS_PROXY` pointed at a closed port: `*`, bare
/// `localhost` and `.localhost` each put curl, Bun and Python back on
/// jiyu. So all three count, and an entry jiyu would otherwise duplicate
/// is left alone.
fn covered(list: Option<&str>, tld: &str) -> bool {
    list.is_some_and(|list| {
        list.split(',')
            .map(str::trim)
            .any(|item| item == "*" || item.trim_start_matches('.').eq_ignore_ascii_case(tld))
    })
}

/// `existing` with jiyu's entry appended, or `None` when it is already
/// covered.
///
/// The user's own exceptions are kept: a company machine's list is the
/// reason its proxy is usable at all, and replacing it would trade one
/// silent failure for another.
pub fn bypass(existing: Option<&str>, tld: &str) -> Option<String> {
    if covered(existing, tld) {
        return None;
    }
    let entry = entry(tld);
    Some(match existing.map(str::trim).filter(|v| !v.is_empty()) {
        Some(list) => format!("{list},{entry}"),
        None => entry,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn jiyus_entry_is_appended_and_the_users_own_exceptions_are_kept() {
        assert_eq!(bypass(None, "localhost").as_deref(), Some(".localhost"));
        assert_eq!(bypass(Some(""), "localhost").as_deref(), Some(".localhost"));
        assert_eq!(
            bypass(Some(".internal.corp,10.0.0.0/8"), "localhost").as_deref(),
            Some(".internal.corp,10.0.0.0/8,.localhost")
        );
        assert_eq!(bypass(None, "test").as_deref(), Some(".test"));
    }

    #[test]
    fn a_list_that_already_lets_jiyus_names_past_is_left_as_it_is() {
        assert_eq!(bypass(Some(".localhost"), "localhost"), None);
        assert_eq!(bypass(Some(".corp,.localhost"), "localhost"), None);
        assert_eq!(bypass(Some(".corp, .localhost "), "localhost"), None);
        // Measured: bare `localhost` and `*` each put curl, Bun and Python
        // back on jiyu, so neither is worth a second entry.
        assert_eq!(bypass(Some("localhost"), "localhost"), None);
        assert_eq!(bypass(Some("*"), "localhost"), None);
        assert_eq!(
            bypass(Some(".localhost"), "test").as_deref(),
            Some(".localhost,.test")
        );
    }

    #[test]
    fn only_the_variables_that_decide_an_https_url_count_as_a_proxy() {
        assert_eq!(
            found(env(&[("HTTPS_PROXY", "http://127.0.0.1:9")]), "localhost"),
            Some(Proxy {
                variable: "HTTPS_PROXY",
                address: "http://127.0.0.1:9".to_owned(),
            })
        );
        assert_eq!(
            found(env(&[("all_proxy", "socks5://127.0.0.1:1080")]), "localhost").map(|p| p.variable),
            Some("all_proxy")
        );
        assert_eq!(
            found(env(&[("HTTP_PROXY", "http://127.0.0.1:9")]), "localhost"),
            None
        );
        assert_eq!(found(env(&[("HTTPS_PROXY", "")]), "localhost"), None);
        assert_eq!(found(env(&[]), "localhost"), None);
    }

    #[test]
    fn both_spellings_are_kept_when_they_hold_different_lists() {
        assert_eq!(
            listed_here(env(&[
                ("NO_PROXY", ".corp.example"),
                ("no_proxy", "intranet.example")
            ]))
            .as_deref(),
            Some(".corp.example,intranet.example")
        );
        assert_eq!(
            listed_here(env(&[("NO_PROXY", ".corp"), ("no_proxy", ".corp")])).as_deref(),
            Some(".corp")
        );
        assert_eq!(
            listed_here(env(&[("NO_PROXY", ""), ("no_proxy", ".corp")])).as_deref(),
            Some(".corp")
        );
        assert_eq!(listed_here(env(&[])), None);
        assert_eq!(
            found(
                env(&[
                    ("HTTPS_PROXY", "http://127.0.0.1:9"),
                    ("NO_PROXY", ".corp"),
                    ("no_proxy", ".localhost")
                ]),
                "localhost"
            ),
            None
        );
    }

    #[test]
    fn a_proxy_the_bypass_list_already_excuses_is_not_in_the_way() {
        let proxied: &'static [(&'static str, &'static str)] = &[("HTTPS_PROXY", "http://127.0.0.1:9")];
        assert!(found(env(proxied), "localhost").is_some());
        assert_eq!(
            found(
                env(&[("HTTPS_PROXY", "http://127.0.0.1:9"), ("NO_PROXY", ".localhost")]),
                "localhost"
            ),
            None
        );
        assert_eq!(
            found(
                env(&[("https_proxy", "http://127.0.0.1:9"), ("no_proxy", "*")]),
                "localhost"
            ),
            None
        );
        assert!(
            found(
                env(&[("HTTPS_PROXY", "http://127.0.0.1:9"), ("NO_PROXY", ".corp")]),
                "localhost"
            )
            .is_some()
        );
    }
}
