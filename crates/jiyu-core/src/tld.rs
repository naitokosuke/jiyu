//! The TLD jiyu assigns names under (ADR 0002, ADR 0032).

use serde::{Deserialize, Serialize};

/// Only names the root zone will never delegate. The CA can vouch for the
/// whole TLD and the resolver file sends all of it to jiyu's DNS, so a
/// public TLD would hand both over for every site under it (ADR 0032).
const ALLOWED: [&str; 3] = ["localhost", "test", "internal"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Tld(&'static str);

impl Tld {
    pub const LOCALHOST: Tld = Tld("localhost");

    pub fn as_str(self) -> &'static str {
        self.0
    }

    #[must_use]
    pub fn covers(self, host: &str) -> bool {
        host.strip_suffix(self.0)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    }

    /// Chrome, Firefox, and Edge resolve `*.localhost` for themselves and
    /// nothing else (ADR 0003).
    pub fn browsers_resolve(self) -> bool {
        self == Self::LOCALHOST
    }
}

impl Default for Tld {
    fn default() -> Self {
        Self::LOCALHOST
    }
}

impl std::fmt::Display for Tld {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::str::FromStr for Tld {
    type Err = String;

    /// With or without the leading dot, in any case.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        allowed(text).ok_or_else(|| {
            format!(
                "`{text}` is not a TLD jiyu assigns names under; write one of .localhost, .test, \
                     or .internal, which no site on the internet can have"
            )
        })
    }
}

fn allowed(text: &str) -> Option<Tld> {
    let wanted = text.trim().trim_start_matches('.');
    ALLOWED
        .into_iter()
        .find(|tld| tld.eq_ignore_ascii_case(wanted))
        .map(Tld)
}

impl<'de> Deserialize<'de> for Tld {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl Serialize for Tld {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    fn is_dns_label(label: &[u8]) -> bool {
        !label.is_empty()
            && label.len() <= crate::label::MAX_LABEL_LEN
            && label
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
            && label[0] != b'-'
            && label[label.len() - 1] != b'-'
    }

    fn any_tld() -> Tld {
        let i: usize = kani::any();
        kani::assume(i < ALLOWED.len());
        Tld(ALLOWED[i])
    }

    #[kani::proof]
    #[kani::unwind(11)]
    fn every_tld_is_a_label_that_parses_back() {
        let tld = any_tld();

        assert!(ALLOWED.contains(&tld.as_str()));
        assert!(is_dns_label(tld.as_str().as_bytes()));
        assert!(allowed(tld.as_str()) == Some(tld));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tld_is_written_with_or_without_its_dot() {
        for text in ["test", ".test", "TEST", " .Test "] {
            assert_eq!(text.parse::<Tld>().unwrap().as_str(), "test", "{text}");
        }
        assert_eq!("internal".parse::<Tld>().unwrap().as_str(), "internal");
        assert_eq!(Tld::default(), Tld::LOCALHOST);
    }

    #[test]
    fn a_tld_someone_else_can_have_is_refused() {
        for text in ["local", "com", "dev", "", ".", "test.", "a.test", "lan"] {
            assert!(text.parse::<Tld>().is_err(), "{text}");
        }
    }

    #[test]
    fn only_localhost_is_resolved_by_browsers_themselves() {
        assert!(Tld::LOCALHOST.browsers_resolve());
        assert!(!"test".parse::<Tld>().unwrap().browsers_resolve());
    }

    #[test]
    fn a_tld_covers_its_own_names_and_no_others() {
        let test: Tld = "test".parse().unwrap();
        for host in ["test", "app.test", "main.shop.test"] {
            assert!(test.covers(host), "{host}");
        }
        for host in ["attacker.example", "contest", "test.example", "app.localhost", ""] {
            assert!(!test.covers(host), "{host}");
        }
    }
}
