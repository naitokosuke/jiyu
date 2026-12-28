pub const PROXY: [&str; 4] = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];

pub const BYPASS: [&str; 2] = ["NO_PROXY", "no_proxy"];

pub fn entry(tld: &str) -> String {
    format!(".{tld}")
}

#[derive(Debug, PartialEq, Eq)]
pub struct Proxy {
    pub variable: &'static str,
    pub address: String,
}

pub fn in_the_way(tld: &str) -> Option<Proxy> {
    found(|name| std::env::var(name).ok(), tld)
}

pub fn bypass_here(tld: &str) -> Option<String> {
    bypass(listed_here(|name| std::env::var(name).ok()).as_deref(), tld)
}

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

fn covered(list: Option<&str>, tld: &str) -> bool {
    list.is_some_and(|list| {
        list.split(',')
            .map(str::trim)
            .any(|item| item == "*" || item.trim_start_matches('.').eq_ignore_ascii_case(tld))
    })
}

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
