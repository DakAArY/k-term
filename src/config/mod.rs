pub mod keys;
pub mod menu;
pub mod theme;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use theme::{ColorConfig, FontConfig, PanelConfig, UiConfig};

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct KtermConfig {
    #[serde(default)]
    pub font: FontConfig,
    #[serde(default)]
    pub colors: ColorConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub panel: PanelConfig,
    /// Action id -> chords; see `keys::ACTIONS`.
    #[serde(default)]
    pub keys: BTreeMap<String, String>,
    /// User themes saved from the colors page, by name.
    #[serde(default)]
    pub themes: BTreeMap<String, ColorConfig>,
}

impl KtermConfig {
    pub fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("kterm").join("kterm.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else { return Self::default() };
        let mut config = match fs::read_to_string(&path) {
            Ok(contents) => toml::from_str(&contents).unwrap_or_else(|e| {
                eprintln!("kterm: {}: {e}; using defaults", path.display());
                Self::default()
            }),
            Err(_) => {
                let mut config = Self::default();
                keys::fill_defaults(&mut config.keys);
                config.save();
                config
            }
        };
        // Listing every action in the file makes it editable by hand, not only from the menu.
        keys::fill_defaults(&mut config.keys);
        config
    }

    /// Re-reads the file for live reload; None (keep the running config) if it is missing or invalid.
    pub fn reload() -> Option<Self> {
        let path = Self::path()?;
        match toml::from_str::<Self>(&fs::read_to_string(&path).ok()?) {
            Ok(mut config) => {
                keys::fill_defaults(&mut config.keys);
                Some(config)
            }
            Err(e) => {
                eprintln!("kterm: {}: {e}; keeping current config", path.display());
                None
            }
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let result = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|_| fs::write(&path, toml::to_string_pretty(self).unwrap_or_default()));
        if let Err(e) = result {
            eprintln!("kterm: cannot save {}: {e}", path.display());
        }
    }
}
