//! User settings, stored as `config.json` in the data folder.

use crate::paths;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Folders measured by each snapshot.
    pub roots: Vec<PathBuf>,
    /// Folders searched for old projects with build folders.
    pub project_roots: Vec<PathBuf>,
    /// Snapshot records folders at least this many MB.
    pub min_mb: u64,
    /// Snapshot records folders at most this deep below each root.
    pub depth: usize,
    /// Projects untouched for fewer days than this are left alone.
    pub project_age_days: f64,
    /// Number of snapshots to keep.
    pub keep_snapshots: usize,
}

impl Default for Config {
    fn default() -> Self {
        let home: Vec<PathBuf> = paths::home().into_iter().collect();
        Config {
            roots: home.clone(),
            project_roots: home,
            min_mb: 2,
            depth: 12,
            project_age_days: 30.0,
            keep_snapshots: 120,
        }
    }
}

impl Config {
    pub fn path(home: &Path) -> PathBuf {
        home.join("config.json")
    }

    pub fn load(home: &Path) -> Config {
        fs::read(Self::path(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        fs::create_dir_all(home)?;
        fs::write(Self::path(home), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}
