//! Port of the `AdminHandler` from `main/admin_handler.py`.
//!
//! Manages whitelist, blacklist and trusted channels.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// Port of the `AdminHandler`.
pub struct AdminHandler {
    data_dir: PathBuf,
    whitelist: Vec<String>,
    blacklist: Vec<String>,
    trusted_channels: HashMap<String, String>,
}

impl AdminHandler {
    /// Creates a new `AdminHandler`.
    pub fn new(data_dir: &str) -> Self {
        let data_dir = PathBuf::from(data_dir);
        fs::create_dir_all(&data_dir).ok();
        let mut handler = Self {
            data_dir,
            whitelist: vec![],
            blacklist: vec![],
            trusted_channels: HashMap::new(),
        };
        handler.load_lists();
        handler.load_trusted_channels();
        handler
    }

    fn whitelist_file(&self) -> PathBuf {
        self.data_dir.join("whitelist.json")
    }
    fn blacklist_file(&self) -> PathBuf {
        self.data_dir.join("blacklist.json")
    }
    fn trusted_channels_file(&self) -> PathBuf {
        self.data_dir.join("trusted_channels.json")
    }

    fn load_lists(&mut self) {
        let wl_file = self.whitelist_file();
        if wl_file.exists() {
            if let Ok(content) = fs::read_to_string(&wl_file) {
                if let Ok(data) = serde_json::from_str::<serde_json::Value>(&content) {
                    self.whitelist = data
                        .get("users")
                        .and_then(|u| u.as_array())
                        .map(|u| {
                            u.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                }
            }
        }
        let bl_file = self.blacklist_file();
        if bl_file.exists() {
            if let Ok(content) = fs::read_to_string(&bl_file) {
                if let Ok(data) = serde_json::from_str::<serde_json::Value>(&content) {
                    self.blacklist = data
                        .get("users")
                        .and_then(|u| u.as_array())
                        .map(|u| {
                            u.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default();
                }
            }
        }
    }

    fn load_trusted_channels(&mut self) {
        let tc_file = self.trusted_channels_file();
        let example_file = self.data_dir.join("trusted_channels.example.json");
        if !tc_file.exists() && example_file.exists() {
            fs::copy(&example_file, &tc_file).ok();
        }
        if tc_file.exists() {
            if let Ok(content) = fs::read_to_string(&tc_file) {
                if let Ok(data) = serde_json::from_str::<serde_json::Value>(&content) {
                    self.trusted_channels = data
                        .get("channels")
                        .and_then(|c| c.as_object())
                        .map(|c| {
                            c.iter()
                                .map(|(k, v)| {
                                    (k.clone(), v.as_str().unwrap_or_default().to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                }
            }
        }
    }

    fn save_trusted_channels(&self) {
        let tc_file = self.trusted_channels_file();
        if let Ok(content) =
            serde_json::to_string_pretty(&serde_json::json!({"channels": self.trusted_channels}))
        {
            fs::write(&tc_file, content).ok();
        }
    }

    fn save_whitelist(&self) {
        let wl_file = self.whitelist_file();
        if let Ok(content) =
            serde_json::to_string_pretty(&serde_json::json!({"users": self.whitelist}))
        {
            fs::write(&wl_file, content).ok();
        }
    }

    fn save_blacklist(&self) {
        let bl_file = self.blacklist_file();
        if let Ok(content) =
            serde_json::to_string_pretty(&serde_json::json!({"users": self.blacklist}))
        {
            fs::write(&bl_file, content).ok();
        }
    }

    pub fn add_whitelist(&mut self, username: &str) -> bool {
        let lowered = username.to_lowercase();
        if !self.whitelist.contains(&lowered) {
            self.whitelist.push(lowered);
            self.save_whitelist();
            true
        } else {
            false
        }
    }

    pub fn remove_whitelist(&mut self, username: &str) -> bool {
        let lowered = username.to_lowercase();
        if let Some(pos) = self.whitelist.iter().position(|u| *u == lowered) {
            self.whitelist.remove(pos);
            self.save_whitelist();
            true
        } else {
            false
        }
    }

    pub fn add_blacklist(&mut self, username: &str) -> bool {
        let lowered = username.to_lowercase();
        if !self.blacklist.contains(&lowered) {
            self.blacklist.push(lowered);
            self.save_blacklist();
            true
        } else {
            false
        }
    }

    pub fn remove_blacklist(&mut self, username: &str) -> bool {
        let lowered = username.to_lowercase();
        if let Some(pos) = self.blacklist.iter().position(|u| *u == lowered) {
            self.blacklist.remove(pos);
            self.save_blacklist();
            true
        } else {
            false
        }
    }

    pub fn is_whitelisted(&self, username: &str) -> bool {
        self.whitelist.contains(&username.to_lowercase())
    }

    pub fn is_blacklisted(&self, username: &str) -> bool {
        self.blacklist.contains(&username.to_lowercase())
    }

    pub fn get_whitelist_list(&self) -> Vec<String> {
        self.whitelist.clone()
    }

    pub fn get_blacklist_list(&self) -> Vec<String> {
        self.blacklist.clone()
    }

    pub fn add_trusted_channel(&mut self, channel_id: &str, channel_name: &str) -> bool {
        if !self.trusted_channels.contains_key(channel_id) {
            self.trusted_channels
                .insert(channel_id.to_string(), channel_name.to_string());
            self.save_trusted_channels();
            true
        } else {
            false
        }
    }

    pub fn remove_trusted_channel(&mut self, channel_id: &str) -> bool {
        if self.trusted_channels.remove(channel_id).is_some() {
            self.save_trusted_channels();
            true
        } else {
            false
        }
    }

    pub fn is_trusted_channel(&self, channel_id: &str) -> bool {
        self.trusted_channels.contains_key(channel_id)
    }

    pub fn get_trusted_channels(&self) -> HashMap<String, String> {
        self.trusted_channels.clone()
    }
}

impl crate::music_downloader::ChannelWhitelist for AdminHandler {
    fn is_trusted_channel(&self, channel_id: &str) -> bool {
        self.trusted_channels.contains_key(channel_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> String {
        let dir = std::env::temp_dir().join(format!("melos-admin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().to_string()
    }

    #[test]
    fn test_blacklist() {
        let mut h = AdminHandler::new(&temp_dir());
        assert!(!h.is_blacklisted("user1"));
        assert!(h.add_blacklist("user1"));
        assert!(h.is_blacklisted("User1"));
        assert!(!h.add_blacklist("user1"));
        assert!(h.remove_blacklist("user1"));
        assert!(!h.is_blacklisted("user1"));
    }

    #[test]
    fn test_trusted_channels() {
        let mut h = AdminHandler::new(&temp_dir());
        assert!(!h.is_trusted_channel("ch1"));
        assert!(h.add_trusted_channel("ch1", "Channel 1"));
        assert!(h.is_trusted_channel("ch1"));
        assert_eq!(h.get_trusted_channels().get("ch1").unwrap(), "Channel 1");
        assert!(h.remove_trusted_channel("ch1"));
        assert!(!h.is_trusted_channel("ch1"));
    }

    #[test]
    fn test_whitelist() {
        let mut h = AdminHandler::new(&temp_dir());
        assert!(!h.is_whitelisted("user1"));
        assert!(h.add_whitelist("user1"));
        assert!(h.is_whitelisted("User1"));
        assert!(h.remove_whitelist("user1"));
        assert!(!h.is_whitelisted("user1"));
    }
}
