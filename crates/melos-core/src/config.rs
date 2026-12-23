//! Port of `main/config.py`.
//!
//! Loads `config.json` (source of truth) and falls back to hardcoded defaults,
//! mirroring the Python `_get(path, default)` dot-path lookup. Environment
//! variables are NOT read — config.json is the only source.

use serde_json::Value;
use std::fs;
use std::path::Path;

/// The full configuration, mirroring every constant in `main/config.py`.
/// The Twitch client ID is NOT here anymore: it lives in the shared env file
/// read by the twitch-auth crate (`~/.local/state/argus/.env`).
#[derive(Debug, Clone)]
pub struct Config {
    // ── Twitch ──
    pub target_channel: String,
    pub admin_users: Vec<String>,

    // ── Command names ──
    pub chat_command_prefix: String,
    pub song_request_command: String,

    // ── Song ──
    pub max_duration_seconds: i64,
    pub audio_quality: i64,
    pub audio_format: String,
    pub song_precheck_timeout: i64,

    // ── Download ──
    pub download_dir: String,
    pub max_workers: i64,
    pub download_timeout: i64,
    pub youtube_category: String,
    pub channel_whitelist_enabled: bool,
    pub trusted_channels_file: String,

    // ── Logging ──
    pub log_level: String,
    pub log_file: String,

    // ── Queue ──
    pub max_queue_size: i64,

    // ── Vote to skip ──
    pub vote_skip_command: String,
    pub vote_required_count: i64,

    // ── Playlist ──
    pub playlist_create_command: String,
    pub playlist_view_command: String,
    pub playlist_add_command: String,
    pub playlist_remove_command: String,
    pub playlist_move_command: String,
    pub playlist_clear_command: String,
    pub playlist_pompa_command: String,
    pub max_pompa_songs: i64,
    pub pump_cooldown_minutes: i64,

    // ── Admin commands ──
    pub admin_blacklist_command: String,
    pub admin_unblacklist_command: String,
    pub admin_blacklist_list_command: String,
    pub admin_skip_command: String,
    pub admin_trust_channel_command: String,
    pub admin_untrust_channel_command: String,
    pub admin_trusted_channels_list_command: String,
    pub admin_remove_queue_command: String,
    pub admin_clear_queue_command: String,
    pub admin_delete_command: String,

    // ── Analytics commands ──
    pub analytics_stats_command: String,
    pub analytics_top_songs_command: String,
    pub analytics_top_users_command: String,
    pub analytics_storia_command: String,

    // ── Music control commands ──
    pub music_volume_command: String,
    pub music_pause_command: String,
    pub music_resume_command: String,
    pub music_repeat_command: String,
    pub music_repeat_off_command: String,
    pub music_next_command: String,
    pub music_queue_info_command: String,
    pub music_duration_command: String,
    pub music_when_command: String,
    pub music_random_command: String,
    pub music_ops_command: String,

    // ── Utility commands ──
    pub utility_help_command: String,
    pub utility_version_command: String,
    pub utility_uptime_command: String,

    // ── Random song cooldown ──
    pub cooldown_file: String,
    pub random_cooldown_seconds: i64,
    pub random_max_attempts: i64,

    // ── Dashboard ──
    pub dashboard_enabled: bool,
    pub dashboard_port: i64,
    pub dashboard_host: String,
}

/// Dot-separated lookup into a nested JSON object, mirroring Python's `_get`.
/// Returns `default` when any segment is missing or the value is null.
fn get<'a>(value: &'a Value, path: &str, default: fn() -> String) -> String {
    let mut current = value;
    for key in path.split('.') {
        match current.get(key) {
            Some(v) if !v.is_null() => current = v,
            _ => return default(),
        }
    }
    match current {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn get_i64(value: &Value, path: &str, default: i64) -> i64 {
    let mut current = value;
    for key in path.split('.') {
        match current.get(key) {
            Some(v) if !v.is_null() => current = v,
            _ => return default,
        }
    }
    current.as_i64().unwrap_or(default)
}

fn get_bool(value: &Value, path: &str, default: bool) -> bool {
    let mut current = value;
    for key in path.split('.') {
        match current.get(key) {
            Some(v) if !v.is_null() => current = v,
            _ => return default,
        }
    }
    current.as_bool().unwrap_or(default)
}

fn get_str_list(value: &Value, path: &str) -> Vec<String> {
    let mut current = value;
    for key in path.split('.') {
        match current.get(key) {
            Some(v) if !v.is_null() => current = v,
            _ => return Vec::new(),
        }
    }
    current
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Written once on first run so the config file exists and is editable.
const DEFAULT_CONFIG: &str = r#"{
  "twitch": { "target_channel": "", "admin_users": [] },
  "song": { "max_duration_seconds": 900, "audio_quality": 192, "audio_format": "mp3" },
  "download": { "download_dir": "~/.local/share/melos/downloads", "youtube_category": "Music", "channel_whitelist_enabled": false },
  "queue": { "max_size": 50 },
  "vote": { "required_count": 3 },
  "playlist": { "max_pompa_songs": 5, "pompa_cooldown_minutes": 15 },
  "dashboard": { "enabled": true, "port": 8070, "host": "0.0.0.0" },
  "logging": { "level": "INFO", "file": "twitch_sr.log" }
}
"#;

fn ensure_default_config(path: &str) {
    let p = Path::new(path);
    if p.exists() {
        return;
    }
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(p, DEFAULT_CONFIG);
}

impl Config {
    /// Loads configuration from `config.json` at `path`, applying defaults for
    /// any missing key (matching the Python fallbacks exactly).
    pub fn load(path: &str) -> Self {
        ensure_default_config(path);
        let raw: Value = if Path::new(path).exists() {
            fs::read_to_string(path)
                .ok()
                .and_then(|c| serde_json::from_str(&c).ok())
                .unwrap_or(Value::Object(Default::default()))
        } else {
            Value::Object(Default::default())
        };

        Config {
            // ── Twitch ──
            target_channel: get(&raw, "twitch.target_channel", || String::new()),
            admin_users: get_str_list(&raw, "twitch.admin_users"),

            // ── Command names ──
            chat_command_prefix: "!".to_string(),
            song_request_command: "sr".to_string(),

            // ── Song ──
            max_duration_seconds: get_i64(&raw, "song.max_duration_seconds", 900),
            audio_quality: get_i64(&raw, "song.audio_quality", 192),
            audio_format: get(&raw, "song.audio_format", || "mp3".to_string()),
            song_precheck_timeout: get_i64(&raw, "song.precheck_timeout", 45),

            // ── Download ──
            download_dir: {
                let d = get(&raw, "download.download_dir", || {
                    "~/.local/share/melos/downloads".to_string()
                });
                if d.starts_with("~/") {
                    if let Ok(h) = std::env::var("HOME") {
                        format!("{h}/{}", &d[2..])
                    } else {
                        d
                    }
                } else {
                    d
                }
            },
            max_workers: 5,
            download_timeout: 60,
            youtube_category: get(&raw, "download.youtube_category", || "Music".to_string()),
            channel_whitelist_enabled: get_bool(&raw, "download.channel_whitelist_enabled", false),
            trusted_channels_file: "data/trusted_channels.json".to_string(),

            // ── Logging ──
            log_level: get(&raw, "logging.level", || "INFO".to_string()),
            log_file: get(&raw, "logging.file", || "twitch_sr.log".to_string()),

            // ── Queue ──
            max_queue_size: get_i64(&raw, "queue.max_size", 50),

            // ── Vote to skip ──
            vote_skip_command: "vote".to_string(),
            vote_required_count: get_i64(&raw, "vote.required_count", 3),

            // ── Playlist ──
            playlist_create_command: "create".to_string(),
            playlist_view_command: "playlist".to_string(),
            playlist_add_command: "add".to_string(),
            playlist_remove_command: "remove".to_string(),
            playlist_move_command: "move".to_string(),
            playlist_clear_command: "clear".to_string(),
            playlist_pompa_command: "pump".to_string(),
            max_pompa_songs: get_i64(&raw, "playlist.max_pompa_songs", 5),
            pump_cooldown_minutes: get_i64(&raw, "playlist.pompa_cooldown_minutes", 15),

            // ── Admin commands ──
            admin_blacklist_command: "blacklist".to_string(),
            admin_unblacklist_command: "unblacklist".to_string(),
            admin_blacklist_list_command: "blacklist_list".to_string(),
            admin_skip_command: "skip".to_string(),
            admin_trust_channel_command: "trust_channel".to_string(),
            admin_untrust_channel_command: "untrust_channel".to_string(),
            admin_trusted_channels_list_command: "trusted_channels".to_string(),
            admin_remove_queue_command: "remove_queue".to_string(),
            admin_clear_queue_command: "clear_queue".to_string(),
            admin_delete_command: "delete".to_string(),

            // ── Analytics commands ──
            analytics_stats_command: "stats".to_string(),
            analytics_top_songs_command: "top_songs".to_string(),
            analytics_top_users_command: "top_users".to_string(),
            analytics_storia_command: "history".to_string(),

            // ── Music control commands ──
            music_volume_command: "volume".to_string(),
            music_pause_command: "pause".to_string(),
            music_resume_command: "resume".to_string(),
            music_repeat_command: "repeat".to_string(),
            music_repeat_off_command: "repeat_off".to_string(),
            music_next_command: "next".to_string(),
            music_queue_info_command: "queue_info".to_string(),
            music_duration_command: "duration".to_string(),
            music_when_command: "when".to_string(),
            music_random_command: "random".to_string(),
            music_ops_command: "ops".to_string(),

            // ── Utility commands ──
            utility_help_command: "help".to_string(),
            utility_version_command: "version".to_string(),
            utility_uptime_command: "uptime".to_string(),

            // ── Random song cooldown ──
            cooldown_file: "data/random_cooldown.json".to_string(),
            random_cooldown_seconds: 3600,
            random_max_attempts: 10,

            // ── Dashboard ──
            dashboard_enabled: get_bool(&raw, "dashboard.enabled", true),
            dashboard_port: get_i64(&raw, "dashboard.port", 8080),
            dashboard_host: get(&raw, "dashboard.host", || "0.0.0.0".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_missing_file_uses_defaults() {
        let c = Config::load("/nonexistent/config.json");
        assert_eq!(c.target_channel, "");
        assert!(c.admin_users.is_empty());
        assert_eq!(c.chat_command_prefix, "!");
        assert_eq!(c.song_request_command, "sr");
        assert_eq!(c.max_duration_seconds, 900);
        assert_eq!(c.audio_quality, 192);
        assert_eq!(c.audio_format, "mp3");
        assert_eq!(c.song_precheck_timeout, 45);
        assert!(c.download_dir.ends_with(".local/share/melos/downloads"));
        assert_eq!(c.max_workers, 5);
        assert_eq!(c.download_timeout, 60);
        assert_eq!(c.youtube_category, "Music");
        assert!(!c.channel_whitelist_enabled);
        assert_eq!(c.trusted_channels_file, "data/trusted_channels.json");
        assert_eq!(c.log_level, "INFO");
        assert_eq!(c.log_file, "twitch_sr.log");
        assert_eq!(c.max_queue_size, 50);
        assert_eq!(c.vote_skip_command, "vote");
        assert_eq!(c.vote_required_count, 3);
        assert_eq!(c.playlist_pompa_command, "pump");
        assert_eq!(c.max_pompa_songs, 5);
        assert_eq!(c.pump_cooldown_minutes, 15);
        assert_eq!(c.admin_skip_command, "skip");
        assert_eq!(c.analytics_stats_command, "stats");
        assert_eq!(c.music_repeat_command, "repeat");
        assert_eq!(c.utility_help_command, "help");
        assert_eq!(c.random_cooldown_seconds, 3600);
        assert!(c.dashboard_enabled);
        assert_eq!(c.dashboard_port, 8080);
        assert_eq!(c.dashboard_host, "0.0.0.0");
    }

    #[test]
    fn load_reads_overrides_from_json() {
        let dir = std::env::temp_dir().join(format!("melos-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(
            &file,
            r#"{
                "twitch": {"target_channel": "testchan", "admin_users": ["a", "b"]},
                "song": {"max_duration_seconds": 600, "audio_quality": 256},
                "download": {"download_dir": "/tmp/dl", "channel_whitelist_enabled": true},
                "queue": {"max_size": 10},
                "vote": {"required_count": 5},
                "dashboard": {"enabled": false, "port": 9999}
            }"#,
        )
        .unwrap();

        let c = Config::load(file.to_str().unwrap());
        assert_eq!(c.target_channel, "testchan");
        assert_eq!(c.admin_users, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(c.max_duration_seconds, 600);
        assert_eq!(c.audio_quality, 256);
        assert_eq!(c.download_dir, "/tmp/dl");
        assert!(c.channel_whitelist_enabled);
        assert_eq!(c.max_queue_size, 10);
        assert_eq!(c.vote_required_count, 5);
        assert!(!c.dashboard_enabled);
        assert_eq!(c.dashboard_port, 9999);
        // Unset keys keep their defaults.
        assert_eq!(c.audio_format, "mp3");
        assert_eq!(c.log_level, "INFO");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_corrupt_json_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("melos-config-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, "not json{{").unwrap();
        let c = Config::load(file.to_str().unwrap());
        assert_eq!(c.max_duration_seconds, 900);
        assert_eq!(c.target_channel, "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
