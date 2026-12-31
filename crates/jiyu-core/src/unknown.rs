use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unknown(BTreeSet<String>);

impl Unknown {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
}

impl<'de> Deserialize<'de> for Unknown {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;

        impl<'de> serde::de::Visitor<'de> for Keys {
            type Value = Unknown;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a table of settings")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Unknown, M::Error> {
                let mut keys = BTreeSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    keys.insert(key);
                }
                Ok(Unknown(keys))
            }
        }

        deserializer.deserialize_map(Keys)
    }
}

impl Serialize for Unknown {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(std::iter::empty::<((), ())>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, Deserialize, Serialize)]
    #[serde(default)]
    struct Table {
        port: u16,
        #[serde(flatten)]
        unknown: Unknown,
    }

    #[test]
    fn a_key_no_field_claimed_is_kept_by_name() {
        let table: Table = serde_json::from_str(r#"{"port": 8443, "lan": {"enabled": true}}"#).unwrap();
        assert_eq!(table.port, 8443);
        assert_eq!(table.unknown.keys().collect::<Vec<_>>(), ["lan"]);
        assert!(!table.unknown.is_empty());

        let known: Table = serde_json::from_str(r#"{"port": 3000}"#).unwrap();
        assert!(known.unknown.is_empty());
    }

    #[test]
    fn what_is_written_back_is_only_what_was_read() {
        let table: Table = serde_json::from_str(r#"{"port": 3000, "tld": "test"}"#).unwrap();
        assert_eq!(serde_json::to_string(&table).unwrap(), r#"{"port":3000}"#);
    }

    #[test]
    fn a_value_that_is_not_a_table_is_refused_by_saying_a_table_was_expected() {
        let err = serde_json::from_str::<Unknown>("8443").unwrap_err();
        assert!(err.to_string().contains("expected a table of settings"), "{err}");
    }
}
