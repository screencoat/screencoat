use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use directories::ProjectDirs;

/// Where Screencoat keeps its files. `SCREENCOAT_HOME` overrides both roots.
#[derive(Clone, Debug)]
pub struct AppDirs {
    pub(crate) config_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
}

impl AppDirs {
    pub fn discover() -> Result<Self> {
        if let Some(home) = std::env::var_os("SCREENCOAT_HOME") {
            return Ok(Self::at(home));
        }
        let find = |name| {
            ProjectDirs::from("dev", name, name)
                .map(|dirs| Self {
                    config_dir: dirs.config_dir().to_path_buf(),
                    data_dir: dirs.data_dir().to_path_buf(),
                })
                .ok_or_else(|| anyhow!("no home directory found"))
        };
        crate::legacy::adopt(find("SnapIt")?, find("Screencoat")?)
    }

    /// Whether `SCREENCOAT_HOME` isolates this run from the user's real data.
    pub fn is_isolated() -> bool {
        std::env::var_os("SCREENCOAT_HOME").is_some()
    }

    /// Keep everything under one root.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            config_dir: root.clone(),
            data_dir: root,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn history_dir(&self) -> PathBuf {
        self.data_dir.join("history")
    }

    pub fn watermark_dir(&self) -> PathBuf {
        self.data_dir.join("watermarks")
    }

    /// Persistent diagnostic log. Kept beside history so `SCREENCOAT_HOME` and the
    /// per-platform data root both contain everything needed to file a report.
    pub fn log_file(&self) -> PathBuf {
        self.data_dir.join("logs").join("screencoat.log")
    }
}
