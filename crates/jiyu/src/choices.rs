//! What the user turned down in `jiyu init`, and the history of each
//! degradable item, kept in the data directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use jiyu_core::health::{History, Item};
use serde::{Deserialize, Serialize};

use crate::store::{read_json_or_default, write_json};

/// Items the user turned down in `jiyu init` (requirements: 縮退と修復).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Choices {
    pub declined: BTreeSet<Item>,
}

impl Choices {
    pub fn load() -> anyhow::Result<Self> {
        Ok(read_json_or_default(&choices_path()?))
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
    if let Ok(socket) = jiyu_platform::paths::control_socket() {
        let change = jiyu_api::ChoiceChange {
            items: items.to_vec(),
            declined,
        };
        if crate::client::set_choices(&socket, &change).await.is_ok() {
            return Ok(());
        }
    }
    Choices::set(items, declined)
}

/// Writes the whole set, for the daemon's one writer.
pub fn save(declined: &BTreeSet<Item>) -> anyhow::Result<()> {
    let choices = Choices {
        declined: declined.clone(),
    };
    write_json(&choices_path()?, &choices)?;
    Ok(())
}

pub fn load_history() -> anyhow::Result<BTreeMap<Item, History>> {
    Ok(read_json_or_default(&history_path()?))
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
