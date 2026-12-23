//! XDG base-directory layout for the standalone executable.
//!
//! - `~/.config/melos/` — `config.json`, `tokens.json`, `data/` (state files:
//!   queue, blacklist, stats, playlists)
//! - `~/.local/share/melos/` — `downloads/` (music library)
//!
//! Honors the standard `$XDG_CONFIG_HOME` and `$XDG_DATA_HOME` overrides.
//! The Python original used CWD-relative paths; the standalone executable
//! uses these system paths instead so it works from any working directory.

use std::path::PathBuf;

/// The resolved directory layout for the bot.
pub struct MelosPaths {
    /// `~/.config/melos` — config and state files.
    pub config_dir: PathBuf,
    /// `~/.local/share/melos` — large user data (downloads).
    pub data_dir: PathBuf,
}

impl MelosPaths {
    /// Resolves the standard directories (honoring XDG overrides) and creates
    /// them if missing.
    pub fn init() -> Self {
        let home = std::env::var("HOME").expect("HOME environment variable not set");
        let xdg_config = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|p| !p.is_empty());
        let xdg_data = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|p| !p.is_empty());
        Self::resolve(&home, xdg_config.as_deref(), xdg_data.as_deref())
    }

    /// Pure resolution logic, separated from env reading for testability.
    fn resolve(home: &str, xdg_config: Option<&str>, xdg_data: Option<&str>) -> Self {
        let config_dir = xdg_config
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(home).join(".config"))
            .join("melos");
        let data_dir = xdg_data
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(home).join(".local/share"))
            .join("melos");

        for dir in [config_dir.join("data"), data_dir.join("downloads")] {
            std::fs::create_dir_all(&dir).ok();
        }

        Self {
            config_dir,
            data_dir,
        }
    }

    /// `~/.config/melos/data`: small state files (queue, blacklist, stats,
    /// playlists, the owned EventSub subscription id).
    pub fn state_dir(&self) -> PathBuf {
        self.config_dir.join("data")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_uses_xdg_overrides_when_set() {
        let p = MelosPaths::resolve("/home/user", Some("/tmp/cfg"), Some("/tmp/dat"));
        assert_eq!(p.config_dir, PathBuf::from("/tmp/cfg/melos"));
        assert_eq!(p.data_dir, PathBuf::from("/tmp/dat/melos"));
    }

    #[test]
    fn resolve_falls_back_to_defaults() {
        let p = MelosPaths::resolve("/home/user", None, None);
        assert_eq!(p.config_dir, PathBuf::from("/home/user/.config/melos"));
        assert_eq!(p.data_dir, PathBuf::from("/home/user/.local/share/melos"));
    }
}
