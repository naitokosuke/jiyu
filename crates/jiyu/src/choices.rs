//! What the user turned down in `jiyu init` or `jiyu untrust`, and the history of each
//! degradable item, kept in the data directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jiyu_core::health::{History, Item};
use serde::{Deserialize, Serialize};

use crate::store::{known_entries, read_json_or_default, write_json};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Choices {
    pub declined: BTreeSet<Item>,
}

impl Choices {
    pub fn load() -> anyhow::Result<Self> {
        Ok(load_choices_from(&choices_path()?))
    }

    /// Records that the user turned `items` down, or accepted them.
    ///
    /// Only for when the daemon is not running to be told (`jiyu init`).
    /// While it runs it owns this file, so that its idea of what the user
    /// turned down and the file cannot drift apart.
    pub fn set(items: &[Item], declined: bool) -> anyhow::Result<()> {
        let mut choices = Self::load()?;
        for item in items {
            if declined {
                choices.declined.insert(*item);
            } else {
                choices.declined.remove(item);
            }
        }
        write_json(&choices_path()?, &choices)?;
        Ok(())
    }
}

/// Records what the user accepted or turned down, telling the daemon when
/// it is running so that it stops announcing a part they turned down at
/// once, and writing the file itself when it is not (`jiyu init`).
pub async fn record(items: &[Item], declined: bool) -> anyhow::Result<()> {
    let socket = jiyu_platform::paths::control_socket()?;
    let change = jiyu_api::ChoiceChange {
        items: items.to_vec(),
        declined,
    };
    crate::client::or_offline(crate::client::set_choices(&socket, &change), || {
        Choices::set(items, declined)
    })
    .await
}

pub fn save(declined: &BTreeSet<Item>) -> anyhow::Result<()> {
    let choices = Choices {
        declined: declined.clone(),
    };
    write_json(&choices_path()?, &choices)?;
    Ok(())
}

pub fn load_history() -> anyhow::Result<BTreeMap<Item, History>> {
    Ok(load_history_from(&history_path()?))
}

pub fn save_history(history: &BTreeMap<Item, History>) -> anyhow::Result<()> {
    write_json(&history_path()?, history)?;
    Ok(())
}

fn choices_path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("choices.json"))
}

fn history_path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("health.json"))
}

#[derive(Default, Deserialize)]
struct ChoicesOnDisk {
    #[serde(default)]
    declined: Vec<serde_json::Value>,
}

fn load_choices_from(path: &Path) -> Choices {
    let file: ChoicesOnDisk = read_json_or_default(path);
    Choices {
        declined: known_entries(path, file.declined).collect(),
    }
}

fn load_history_from(path: &Path) -> BTreeMap<Item, History> {
    let file: serde_json::Map<String, serde_json::Value> = read_json_or_default(path);
    let entries = file
        .into_iter()
        .map(|(item, history)| serde_json::Value::Array(vec![serde_json::Value::String(item), history]));
    known_entries(path, entries).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_choice_a_newer_jiyu_wrote_leaves_the_known_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("choices.json");
        fs::write(&path, r#"{"declined":["trust","from-the-future","autostart"]}"#).unwrap();

        let choices = load_choices_from(&path);

        assert_eq!(choices.declined, BTreeSet::from([Item::Trust, Item::Autostart]));
    }

    #[test]
    fn a_history_a_newer_jiyu_wrote_leaves_the_known_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("health.json");
        fs::write(
            &path,
            r#"{"trust":{"was_ok":true,"notified":false},
                "from-the-future":{"was_ok":true,"notified":true},
                "network":{"was_ok":false,"notified":true}}"#,
        )
        .unwrap();

        let history = load_history_from(&path);

        assert_eq!(
            history,
            BTreeMap::from([
                (
                    Item::Trust,
                    History {
                        was_ok: true,
                        notified: false
                    }
                ),
                (
                    Item::Network,
                    History {
                        was_ok: false,
                        notified: true
                    }
                ),
            ])
        );
    }

    #[test]
    fn a_file_that_is_not_json_reads_as_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("choices.json");
        fs::write(&path, b"{ not json").unwrap();

        assert!(load_choices_from(&path).declined.is_empty());
        assert!(load_history_from(&path).is_empty());
    }

    #[test]
    fn a_choices_file_that_is_missing_empty_or_of_the_wrong_shape_reads_as_nothing_declined() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("choices.json");
        assert!(load_choices_from(&path).declined.is_empty(), "missing");
        for text in [
            "",
            "{}",
            r#"{"declined":"trust"}"#,
            r#"{"declined":{"trust":true}}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(load_choices_from(&path).declined.is_empty(), "{text:?}");
        }

        fs::write(
            &path,
            r#"{"declined":["trust",3,null,"trust",{"x":1},"autostart"]}"#,
        )
        .unwrap();
        assert_eq!(
            load_choices_from(&path).declined,
            BTreeSet::from([Item::Trust, Item::Autostart]),
            "what is not a name is skipped, and a name given twice is kept once"
        );
    }

    #[test]
    fn a_history_entry_of_the_wrong_shape_is_skipped_and_a_list_reads_as_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("health.json");
        fs::write(
            &path,
            r#"{"trust":"ok","network":{"was_ok":true,"notified":false},"autostart":[true]}"#,
        )
        .unwrap();
        assert_eq!(
            load_history_from(&path),
            BTreeMap::from([(
                Item::Network,
                History {
                    was_ok: true,
                    notified: false
                }
            )])
        );

        fs::write(&path, r#"[{"was_ok":true,"notified":false}]"#).unwrap();
        assert!(load_history_from(&path).is_empty());
    }
}
