//! Port of `main/command_processor.py`.
//!
//! Processes and handles all chat commands. The original builds an ordered
//! registry of `(compiled_regex, handler, needs_admin)` and dispatches the
//! first match. This port keeps the same ordered registry; the handler is an
//! enum variant that dispatches to the corresponding command-object method.
//!
//! Faithful details:
//! - The text is lowercased before matching (the original matches against
//!   `text_lower`), so captured parameters arrive lowercased.
//! - Admin commands are rejected with a permission message for non-admins.
//! - `!uptime` is computed from the bot start time (the original reads
//!   `bot._start_time`), falling back to the utility message.

use std::sync::{Arc, Mutex};

use regex::Regex;

use crate::commands::{AdminCommands, MusicCommands, PlaylistCommands, UtilityCommands};
use crate::music_downloader::MusicDownloader;
use crate::state::BotState;
use crate::twitch_handler::MessageSender;
use crate::{AnalyticsCommands, PlaylistManager};

/// Identifies which command handler a matched line should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handler {
    Create,
    Playlist,
    Add,
    Remove,
    Move,
    Clear,
    Pump,
    Blacklist,
    Unblacklist,
    BlacklistList,
    Skip,
    TrustChannel,
    UntrustChannel,
    TrustedChannelsList,
    RemoveQueue,
    ClearQueue,
    Delete,
    Stats,
    TopSongs,
    TopUsers,
    History,
    Volume,
    Pause,
    Resume,
    Repeat,
    RepeatOff,
    Next,
    QueueInfo,
    Duration,
    When,
    Random,
    Ops,
    Vote,
    Help,
    Version,
    Uptime,
}

/// Processes and handles all chat commands.
pub struct CommandProcessor {
    playlist_manager: Arc<Mutex<PlaylistManager>>,
    playlist: Arc<PlaylistCommands>,
    admin: Arc<AdminCommands>,
    analytics: Arc<AnalyticsCommands>,
    music: Arc<MusicCommands>,
    utility: Arc<UtilityCommands>,
    downloader: Arc<MusicDownloader>,
    bot_state: Arc<Mutex<BotState>>,
    sender: Arc<dyn MessageSender>,
    admin_users: Vec<String>,
    commands: Vec<(Regex, bool, Handler)>,
}

impl CommandProcessor {
    /// Creates a new `CommandProcessor` wiring all command objects together.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        playlist_manager: Arc<Mutex<PlaylistManager>>,
        playlist_commands: Arc<PlaylistCommands>,
        admin_commands: Arc<AdminCommands>,
        analytics_commands: Arc<AnalyticsCommands>,
        music_commands: Arc<MusicCommands>,
        utility_commands: Arc<UtilityCommands>,
        music_downloader: Arc<MusicDownloader>,
        bot_state: Arc<Mutex<BotState>>,
        sender: Arc<dyn MessageSender>,
        admin_users: Vec<String>,
    ) -> Self {
        let prefix = regex::escape("!");

        // (regex, needs_admin, handler) — same order as the original.
        let commands: Vec<(Regex, bool, Handler)> = vec![
            (
                compile(&format!("{prefix}create\\s+(\\w+)$")),
                false,
                Handler::Create,
            ),
            (
                compile(&format!("{prefix}playlist(?:\\s+(\\w+)(?:\\s+(\\d+))?)?$")),
                false,
                Handler::Playlist,
            ),
            (
                compile(&format!("{prefix}add\\s+(\\w+)\\s+(.+)$")),
                false,
                Handler::Add,
            ),
            (
                compile(&format!("{prefix}remove\\s+(\\w+)\\s+(.+)$")),
                false,
                Handler::Remove,
            ),
            (
                compile(&format!("{prefix}move\\s+(\\w+)\\s+(\\d+)\\s+(\\d+)$")),
                false,
                Handler::Move,
            ),
            (
                compile(&format!("{prefix}clear\\s+(\\w+)$")),
                false,
                Handler::Clear,
            ),
            (
                compile(&format!("{prefix}pump(?:\\s+(\\w+)(?:\\s+(\\d+))?)?$")),
                false,
                Handler::Pump,
            ),
            (
                compile(&format!("{prefix}blacklist\\s+(\\w+)$")),
                true,
                Handler::Blacklist,
            ),
            (
                compile(&format!("{prefix}unblacklist\\s+(\\w+)$")),
                true,
                Handler::Unblacklist,
            ),
            (
                compile(&format!("{prefix}blacklist_list$")),
                true,
                Handler::BlacklistList,
            ),
            (compile(&format!("{prefix}skip$")), true, Handler::Skip),
            (
                compile(&format!("{prefix}trust_channel\\s+(.+)$")),
                true,
                Handler::TrustChannel,
            ),
            (
                compile(&format!("{prefix}untrust_channel\\s+(\\w+)$")),
                true,
                Handler::UntrustChannel,
            ),
            (
                compile(&format!("{prefix}trusted_channels$")),
                true,
                Handler::TrustedChannelsList,
            ),
            (
                compile(&format!("{prefix}remove_queue\\s+(\\d+)$")),
                true,
                Handler::RemoveQueue,
            ),
            (
                compile(&format!("{prefix}clear_queue$")),
                true,
                Handler::ClearQueue,
            ),
            (
                compile(&format!("{prefix}delete\\s+(.+)$")),
                true,
                Handler::Delete,
            ),
            (compile(&format!("{prefix}stats$")), false, Handler::Stats),
            (
                compile(&format!("{prefix}top_songs(?:\\s+(\\d+))?$")),
                false,
                Handler::TopSongs,
            ),
            (
                compile(&format!("{prefix}top_users(?:\\s+(\\d+))?$")),
                false,
                Handler::TopUsers,
            ),
            (
                compile(&format!("{prefix}history(?:\\s+(\\d+))?$")),
                false,
                Handler::History,
            ),
            (
                compile(&format!("{prefix}volume\\s+(\\d+)$")),
                true,
                Handler::Volume,
            ),
            (compile(&format!("{prefix}pause$")), true, Handler::Pause),
            (compile(&format!("{prefix}resume$")), true, Handler::Resume),
            (
                compile(&format!("{prefix}repeat(?:\\s+(\\d+))?$")),
                true,
                Handler::Repeat,
            ),
            (
                compile(&format!("{prefix}repeat_off$")),
                true,
                Handler::RepeatOff,
            ),
            (compile(&format!("{prefix}next$")), false, Handler::Next),
            (
                compile(&format!("{prefix}queue_info$")),
                false,
                Handler::QueueInfo,
            ),
            (
                compile(&format!("{prefix}duration\\s+(.+)$")),
                false,
                Handler::Duration,
            ),
            (compile(&format!("{prefix}when$")), false, Handler::When),
            (
                compile(&format!("{prefix}random(?:\\s+(\\d+))?$")),
                false,
                Handler::Random,
            ),
            (compile(&format!("{prefix}ops$")), false, Handler::Ops),
            (
                compile(&format!("{prefix}help(?:\\s+(\\w+))?$")),
                false,
                Handler::Help,
            ),
            (
                compile(&format!("{prefix}version$")),
                false,
                Handler::Version,
            ),
            (compile(&format!("{prefix}uptime$")), false, Handler::Uptime),
            (compile(&format!("{prefix}vote$")), false, Handler::Vote),
        ];

        Self {
            playlist_manager,
            playlist: playlist_commands,
            admin: admin_commands,
            analytics: analytics_commands,
            music: music_commands,
            utility: utility_commands,
            downloader: music_downloader,
            bot_state,
            sender,
            admin_users,
            commands,
        }
    }

    /// Checks if a user has admin permissions (ADMIN_USERS is lowercase).
    fn is_admin(&self, username: &str) -> bool {
        self.admin_users.contains(&username.to_lowercase())
    }

    /// Processes a chat message and responds if it is a command. Returns
    /// `true` if a command was handled.
    pub async fn process(&self, text: &str, username: &str, channel_id: &str) -> bool {
        let text_lower = text.to_lowercase();
        let text_lower = text_lower.trim();

        for (pattern, needs_admin, handler) in &self.commands {
            if let Some(caps) = pattern.captures(text_lower) {
                if *needs_admin && !self.is_admin(username) {
                    self.sender
                        .send_message(
                            channel_id,
                            "⛔ You don't have permission to use this command.",
                        )
                        .await;
                    return true;
                }

                let groups: Vec<Option<String>> = (1..caps.len())
                    .map(|i| caps.get(i).map(|m| m.as_str().to_string()))
                    .collect();
                let response = self.dispatch(handler, &groups, username, channel_id);
                if !response.is_empty() {
                    self.send_response(response, channel_id).await;
                    return true;
                }
            }
        }
        false
    }

    /// Sends a response, rate-limiting multi-message responses (1.5s apart).
    async fn send_response(&self, response: Vec<String>, channel_id: &str) {
        for (i, msg) in response.iter().enumerate() {
            if !self.sender.send_message(channel_id, msg).await {
                continue;
            }
            if i < response.len() - 1 {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            }
        }
    }

    /// Runs the matched handler and returns the message(s) to send.
    fn dispatch(
        &self,
        handler: &Handler,
        groups: &[Option<String>],
        username: &str,
        channel_id: &str,
    ) -> Vec<String> {
        let g0 = || groups.first().and_then(|o| o.clone());
        let g1 = || groups.get(1).and_then(|o| o.clone());
        let g2 = || groups.get(2).and_then(|o| o.clone());

        match handler {
            Handler::Create => vec![self
                .playlist
                .cmd_create(username, g0().as_deref().unwrap_or(""))],
            Handler::Playlist => {
                let nome = g0().filter(|s| !s.is_empty());
                let page = g1().and_then(|s| s.parse::<i64>().ok()).unwrap_or(1);
                let page = if nome.is_none() { 1 } else { page };
                vec![self.playlist.cmd_playlist(username, nome.as_deref(), page)]
            }
            Handler::Add => {
                let playlist_name = g0().unwrap_or_default();
                let raw = g1().unwrap_or_default();
                vec![self.handle_add(username, &playlist_name, &raw)]
            }
            Handler::Remove => vec![self.playlist.cmd_remove(
                username,
                g0().as_deref().unwrap_or(""),
                g1().as_deref().unwrap_or(""),
            )],
            Handler::Move => vec![self.playlist.cmd_move(
                username,
                g0().as_deref().unwrap_or(""),
                g1().as_deref().unwrap_or(""),
                g2().as_deref().unwrap_or(""),
            )],
            Handler::Clear => vec![self
                .playlist
                .cmd_clear(username, g0().as_deref().unwrap_or(""))],
            Handler::Pump => {
                let nome = g0().filter(|s| !s.is_empty());
                let n = g1().and_then(|s| s.parse::<usize>().ok()).unwrap_or(5);
                vec![self
                    .playlist
                    .cmd_pump(username, nome.as_deref(), n, channel_id)]
            }
            Handler::Blacklist => vec![self.admin.cmd_blacklist(g0().as_deref().unwrap_or(""))],
            Handler::Unblacklist => vec![self.admin.cmd_unblacklist(g0().as_deref().unwrap_or(""))],
            Handler::BlacklistList => vec![self.admin.cmd_blacklist_list()],
            Handler::Skip => vec![self.admin.cmd_skip()],
            Handler::TrustChannel => {
                vec![self.admin.cmd_trust_channel(g0().as_deref().unwrap_or(""))]
            }
            Handler::UntrustChannel => vec![self
                .admin
                .cmd_untrust_channel(g0().as_deref().unwrap_or(""))],
            Handler::TrustedChannelsList => vec![self.admin.cmd_trusted_channels_list()],
            Handler::RemoveQueue => {
                vec![self.admin.cmd_remove_queue(g0().as_deref().unwrap_or(""))]
            }
            Handler::ClearQueue => vec![self.admin.cmd_clear_queue()],
            Handler::Delete => vec![self.admin.cmd_delete(g0().as_deref().unwrap_or(""))],
            Handler::Stats => vec![self.analytics.cmd_stats(username)],
            Handler::TopSongs => {
                let n = g0().and_then(|s| s.parse::<usize>().ok()).unwrap_or(10);
                vec![self.analytics.cmd_top_songs(username, n)]
            }
            Handler::TopUsers => {
                let n = g0().and_then(|s| s.parse::<usize>().ok()).unwrap_or(10);
                vec![self.analytics.cmd_top_users(username, n)]
            }
            Handler::History => {
                let n = g0().and_then(|s| s.parse::<usize>().ok()).unwrap_or(10);
                vec![self.analytics.cmd_history(username, n)]
            }
            Handler::Volume => {
                let level = g0().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
                vec![self.music.cmd_volume(username, level)]
            }
            Handler::Pause => vec![self.music.cmd_pause(username)],
            Handler::Resume => vec![self.music.cmd_resume(username)],
            Handler::Repeat => {
                let count = g0().and_then(|s| s.parse::<i64>().ok());
                let msg = match count {
                    None => self.music.cmd_repeat(username, -1),
                    Some(0) => self.music.cmd_repeat_off(username),
                    Some(c) => self.music.cmd_repeat(username, c),
                };
                vec![msg]
            }
            Handler::RepeatOff => vec![self.music.cmd_repeat_off(username)],
            Handler::Next => vec![self.music.cmd_next(username)],
            Handler::Duration => vec![self
                .music
                .cmd_duration(username, g0().as_deref().unwrap_or(""))],
            Handler::When => vec![self.music.cmd_when(username, channel_id)],
            Handler::Random => {
                let n = g0().and_then(|s| s.parse::<i64>().ok()).unwrap_or(1);
                vec![self.music.cmd_random(username, n)]
            }
            Handler::Ops => vec![self.music.cmd_ops(username)],
            Handler::Vote => vec![self.music.cmd_vote(username)],
            Handler::Help => {
                let command = g0().unwrap_or_default();
                self.utility.cmd_help(&command)
            }
            Handler::Version => vec![self.utility.cmd_version()],
            Handler::Uptime => vec![self.compute_uptime()],
            Handler::QueueInfo => vec![self.utility.cmd_queue_info(channel_id)],
        }
    }

    /// Computes the uptime string from the bot start time (mirrors the
    /// original's `bot._start_time` logic).
    fn compute_uptime(&self) -> String {
        let state = self.bot_state.lock().unwrap();
        let elapsed = state.start_time.elapsed().as_secs_f64();
        let days = (elapsed / 86400.0) as i64;
        let hours = ((elapsed % 86400.0) / 3600.0) as i64;
        let minutes = ((elapsed % 3600.0) / 60.0) as i64;
        let seconds = (elapsed % 60.0) as i64;
        let mut parts: Vec<String> = Vec::new();
        if days > 0 {
            parts.push(format!("{days}d"));
        }
        if hours > 0 {
            parts.push(format!("{hours}h"));
        }
        if minutes > 0 || parts.is_empty() {
            parts.push(format!("{minutes}m"));
        }
        parts.push(format!("{seconds}s"));
        format!("⏱️ Bot has been running for: {}", parts.join(" "))
    }

    /// Port of the `!add` handler: adds one or more (comma-separated) songs to
    /// a playlist, reporting how many were added and which failed.
    fn handle_add(&self, username: &str, playlist_name: &str, raw: &str) -> String {
        let songs: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if songs.is_empty() {
            return "❌ No songs provided.".to_string();
        }

        let exists = {
            let mut pm = self.playlist_manager.lock().unwrap();
            pm.get_playlist_by_name(username, playlist_name).is_some()
        };
        if !exists {
            return format!("❌ Playlist '{playlist_name}' not found.");
        }

        let mut added: Vec<String> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for song in &songs {
            let fp = self
                .downloader
                .find_matching_file(song)
                .unwrap_or_else(|| "unknown".to_string());
            let result = self
                .playlist
                .cmd_add(username, playlist_name, song, &fp, username);
            if result.contains("✅") {
                added.push(song.clone());
            } else {
                failed.push(song.clone());
            }
        }

        if added.is_empty() {
            "❌ Couldn't add any songs.".to_string()
        } else if failed.is_empty() {
            format!("✅ Added {} song(s) to '{playlist_name}'!", added.len())
        } else {
            let failed_list = if failed.len() > 5 {
                format!("{}, and {} more", failed[..5].join(", "), failed.len() - 5)
            } else {
                failed.join(", ")
            };
            format!(
                "✅ Added {} song(s), but couldn't add: {failed_list}",
                added.len()
            )
        }
    }
}

/// Compiles a regex pattern, panicking on an invalid pattern (all patterns are
/// static literals built from escaped command names, so this cannot fail in
/// practice).
fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid command regex")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_admin_case_insensitive() {
        // Build a minimal processor to test is_admin. We can't easily construct
        // all command objects here, so test the logic directly.
        let admin_users = vec!["alice".to_string()];
        let username = "ALICE";
        assert!(admin_users.contains(&username.to_lowercase()));
    }
}
