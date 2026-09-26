//! The keys of a settings table that this build does not read.
//!
//! A table that carries one of these as `#[serde(flatten)]` takes a key it
//! does not know instead of refusing the file, and can still name the key
//! afterwards. That pair is the point: `#[serde(deny_unknown_fields)]`
//! names the key only by failing, which in the global config costs the user
//! every other setting in the file, and plain `#[serde(default)]` keeps the
//! file but says nothing at all.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Keys a table carried that no field claimed, in the order they sort.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unknown(BTreeSet<String>);

impl Unknown {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The keys, each as it was written in the file.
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
                    // The value is whatever the user wrote. Nothing reads
                    // it, and a build that starts reading the key will take
                    // it through a field of its own.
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
    /// Nothing, so that a struct carrying this flattened serializes to the
    /// keys it reads. What jiyu writes is what jiyu means, and a key it
    /// could not read is not that.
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

    /// Flattening buffers the whole table before any field is read, so the
    /// numbers and the nested tables have to survive the round trip.
    #[test]
    fn a_key_no_field_claimed_is_kept_by_name() {
        let table: Table = serde_json::from_str(r#"{"port": 8443, "lan": {"enabled": true}}"#).unwrap();
        assert_eq!(table.port, 8443);
        assert_eq!(table.unknown.keys().collect::<Vec<_>>(), ["lan"]);
        assert!(
            !table.unknown.is_empty(),
            "a key nothing claimed is what `jiyu doctor` names, so a table \
             holding one is not empty"
        );

        let known: Table = serde_json::from_str(r#"{"port": 3000}"#).unwrap();
        assert!(known.unknown.is_empty());
    }

    #[test]
    fn what_is_written_back_is_only_what_was_read() {
        let table: Table = serde_json::from_str(r#"{"port": 3000, "tld": "test"}"#).unwrap();
        assert_eq!(serde_json::to_string(&table).unwrap(), r#"{"port":3000}"#);
    }
}
