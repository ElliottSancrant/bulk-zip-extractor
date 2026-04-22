use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Persistent user settings stored in a small JSON file in the OS config dir.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub last_output_folder: Option<PathBuf>,
    pub window_width: f32,
    pub window_height: f32,
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            last_output_folder: None,
            window_width: 820.0,
            window_height: 620.0,
            window_x: None,
            window_y: None,
        }
    }
}

impl AppConfig {
    /// Path to the JSON config file. Falls back to the current dir if the
    /// platform config dir cannot be resolved.
    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("bulk-zip-extractor").join("config.json")
    }

    /// Read the config file from disk, returning defaults on any error.
    pub fn load() -> Self {
        let path = Self::config_path();
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<AppConfig>(&text).unwrap_or_default(),
            Err(_) => AppConfig::default(),
        }
    }

    /// Write the config file to disk. Errors are swallowed on purpose; a
    /// failure to save preferences shouldn't crash the app.
    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = fs::write(&path, text);
        }
    }

    pub fn window_size(&self) -> [f32; 2] {
        [self.window_width.max(400.0), self.window_height.max(300.0)]
    }

    pub fn window_pos(&self) -> Option<[f32; 2]> {
        match (self.window_x, self.window_y) {
            (Some(x), Some(y)) => Some([x, y]),
            _ => None,
        }
    }

    pub fn set_window_size(&mut self, size: [f32; 2]) {
        self.window_width = size[0];
        self.window_height = size[1];
    }

    pub fn set_output_folder(&mut self, p: Option<&Path>) {
        self.last_output_folder = p.map(|p| p.to_path_buf());
    }
}
