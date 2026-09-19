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
