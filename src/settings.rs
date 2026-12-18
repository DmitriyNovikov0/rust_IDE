//! User settings, kept in a small `key = value` file between runs.
//!
//! Windows: `%APPDATA%\Rust-IDE\settings.ini`.
//! Elsewhere: `$XDG_CONFIG_HOME/rust-ide/settings.ini`, or `~/.config/...`.
//! Unknown keys and bad values are ignored, so an old or hand-edited file
//! never stops the editor from starting.

use std::path::PathBuf;

/// How open tabs are laid out when they do not fit in one row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabLayout {
    /// One row; extra tabs scroll sideways (arrow buttons, mouse wheel).
    #[default]
    Scroll,
    /// As many rows as needed, like PhpStorm's "Multiple rows".
    Wrap,
}

impl TabLayout {
    fn key(self) -> &'static str {
        match self {
            Self::Scroll => "scroll",
            Self::Wrap => "wrap",
        }
    }

    fn from_key(value: &str) -> Option<Self> {
        match value {
            "scroll" => Some(Self::Scroll),
            "wrap" => Some(Self::Wrap),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub tab_layout: TabLayout,
}

impl Settings {
    /// Reads the settings file. A missing or unreadable file gives defaults.
    pub fn load() -> Self {
        settings_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// Writes the settings file, creating its folder. `Err` is a banner message.
    pub fn save(&self) -> Result<(), String> {
        let path = settings_path().ok_or("no folder for settings (APPDATA/HOME not set)")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        }
        std::fs::write(&path, self.to_text()).map_err(|err| format!("{}: {err}", path.display()))
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "tab_layout" {
                if let Some(layout) = TabLayout::from_key(value.trim()) {
                    settings.tab_layout = layout;
                }
            }
        }
        settings
    }

    fn to_text(self) -> String {
        format!(
            "# Rust-IDE settings\n# tab_layout: scroll | wrap\ntab_layout = {}\n",
            self.tab_layout.key()
        )
    }
}

fn settings_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("settings.ini"))
}

/// Folder for the editor's own files: settings and saved sessions.
///
/// Windows: `%APPDATA%\Rust-IDE`. Elsewhere: `$XDG_CONFIG_HOME/rust-ide`,
/// or `~/.config/rust-ide`. `None` when neither variable is set.
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Rust-IDE"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|dir| dir.join("rust-ide"))
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, TabLayout};

    #[test]
    fn round_trip_and_tolerant_parse() {
        let wrap = Settings {
            tab_layout: TabLayout::Wrap,
        };
        assert_eq!(Settings::parse(&wrap.to_text()), wrap);
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(
            Settings::parse("tab_layout = sideways\njunk"),
            Settings::default()
        );
        assert_eq!(
            Settings::parse("  tab_layout=wrap  ").tab_layout,
            TabLayout::Wrap
        );
    }
}
