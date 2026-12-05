//! Port of the command classes from `commands/`.
//!
//! These are routing/formatting wrappers over the core classes.

use crate::music_downloader::MusicDownloader;
use crate::state::{BotState, RepeatMode};
use crate::{admin_handler::AdminHandler, PlaylistManager, RequestQueue, SongRequest};
use rand::Rng;
use std::sync::{Arc, Mutex};

/// Port of the `UtilityCommands`.
pub struct UtilityCommands {
    request_queue: Option<Arc<Mutex<RequestQueue>>>,
    music_downloader: Option<Arc<MusicDownloader>>,
    version: String,
}

impl UtilityCommands {
    /// Creates a new `UtilityCommands`.
    pub fn new(
        request_queue: Option<Arc<Mutex<RequestQueue>>>,
        music_downloader: Option<Arc<MusicDownloader>>,
        version: String,
    ) -> Self {
        Self {
            request_queue,
            music_downloader,
            version,
        }
    }

    /// Port of the `cmd_help` method.
    pub fn cmd_help(&self, command: &str) -> Vec<String> {
        if command.is_empty() {
            return vec![
                "📚 1/3 [MUSIC]: !sr <url/title> • !random [N] • !duration <song> • !when | [PLAYLIST]: !create <name> • !playlist [n] • !add <pl> <song> • !remove <pl> <pos> • !move <pl> <p1> <p2> • !clear <pl> • !pump <pl> [N]".to_string(),
                "📚 2/3 [MOD]: !blacklist/!unblacklist <user> • !blacklist_list • !skip • !remove_queue <pos> • !clear_queue • !volume <0-100> | [STATS]: !stats • !top_songs [N] • !top_users [N] • !history_played [N]".to_string(),
                "📚 3/3 [CTRL]: !pause/!resume • !repeat/!repeat_off • !next • !queue_info • !ops | [UTIL]: !help [cmd] • !version • !uptime".to_string(),
            ];
        }

        let commands = [
            ("sr", "!sr <song> - Request a song"),
            ("create", "!create <name> - Create playlist"),
            ("playlist", "!playlist [name] - Show playlists or songs"),
            ("add", "!add <playlist> - Add current song to playlist"),
            (
                "remove",
                "!remove <playlist> <position> - Remove song from playlist",
            ),
            (
                "move",
                "!move <playlist> <pos1> <pos2> - Swap songs in playlist",
            ),
            ("clear", "!clear <playlist> - Clear a playlist"),
            (
                "pump",
                "!pump <playlist> [N] - Pump N random songs from playlist",
            ),
            ("blacklist", "!blacklist <user> - Add to blacklist (admin)"),
            (
                "unblacklist",
                "!unblacklist <user> - Remove from blacklist (admin)",
            ),
            ("blacklist_list", "!blacklist_list - Show blacklist"),
            (
                "queue_info",
                "!queue_info - Show the next songs in the queue",
            ),
            ("skip", "!skip - Skip current song (admin)"),
            (
                "remove_queue",
                "!remove_queue <position> - Remove from queue",
            ),
            ("clear_queue", "!clear_queue - Clear the queue"),
            ("volume", "!volume <0-100> - Set volume (admin)"),
            ("stats", "!stats - View general statistics"),
            ("top_songs", "!top_songs [N] - Top N requested songs"),
            ("top_users", "!top_users [N] - Top N users"),
            (
                "history_played",
                "!history_played [N] - History of last N songs played",
            ),
            ("pause", "!pause - Pause playback"),
            ("resume", "!resume - Resume playback from pause"),
            ("repeat", "!repeat [N] - Set repeat (default 1)"),
            ("repeat_off", "!repeat_off - Disable repeat"),
            ("next", "!next - Next song"),
            ("duration", "!duration <song> - Show song duration"),
            ("when", "!when - Estimate when your next song will play"),
            ("random", "!random [N] - Play N random songs from library"),
            ("help", "!help [command] - Show help"),
            ("version", "!version - Show bot version"),
            (
                "ops",
                "!ops - Remove the last song you added from the queue",
            ),
            ("uptime", "!uptime - Show uptime"),
        ];

        for (key, value) in commands {
            if key == command {
                return vec![format!("📖 **{command}**: {value}")];
            }
        }
        vec![format!(
            "❌ Command '{command}' not found. Use !help for the full list."
        )]
    }

    /// Port of the `cmd_version` method.
    pub fn cmd_version(&self) -> String {
        format!("🔧 Twitch Song Request Bot v{}", self.version)
    }

    /// Port of the `cmd_uptime` method.
    pub fn cmd_uptime(&self) -> String {
        "⏱️ Uptime info unavailable.".to_string()
    }

    /// Port of the `cmd_queue_info` method.
    pub fn cmd_queue_info(&self, channel_id: &str) -> String {
        let _ = channel_id;
        let (Some(queue), Some(downloader)) = (&self.request_queue, &self.music_downloader) else {
            return "❌ Unable to access the queue.".to_string();
        };

        // Hold the guard for the whole loop: get_items returns references into
        // the queue, which are only valid while the lock is held.
        let guard = queue.lock().unwrap();
        let songs = guard.get_items(5);
        if songs.is_empty() {
            return "🎵 The queue is empty.".to_string();
        }

        let mut lines = vec!["🎵 **Next songs in queue:**".to_string()];
        for (i, request) in (1..).zip(songs.iter()) {
            if let Some(song_info) = downloader.get_song_info(&request.query) {
                let title = song_info
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                let duration_seconds = song_info
                    .get("duration")
                    .and_then(|d| d.as_i64())
                    .unwrap_or(0);
                let duration_str = if duration_seconds > 0 {
                    let minutes = duration_seconds / 60;
                    let seconds = duration_seconds % 60;
                    format!("{minutes}:{seconds:02}")
                } else {
                    "N/D".to_string()
                };
                lines.push(format!("{i}. **{title}** ({duration_str})"));
            } else {
                lines.push(format!("{i}. {}", request.query));
            }
        }
        lines.join("\n")
    }
}

/// Port of the `PlaylistCommands`.
pub struct PlaylistCommands {
    playlist_manager: Arc<Mutex<PlaylistManager>>,
    request_queue: Arc<Mutex<RequestQueue>>,
    music_downloader: Arc<MusicDownloader>,
}

impl PlaylistCommands {
    /// Creates a new `PlaylistCommands`.
    pub fn new(
        playlist_manager: Arc<Mutex<PlaylistManager>>,
        request_queue: Arc<Mutex<RequestQueue>>,
        music_downloader: Arc<MusicDownloader>,
    ) -> Self {
        Self {
            playlist_manager,
            request_queue,
            music_downloader,
        }
    }

    /// Port of the `cmd_create` method.
    pub fn cmd_create(&self, username: &str, name: &str) -> String {
        let playlist = self
            .playlist_manager
            .lock()
            .unwrap()
            .create_playlist(username, name);
        match playlist {
            None => format!("❌ A playlist with the name '{name}' already exists"),
            Some(_) => format!("✅ Playlist '{name}' created!"),
        }
    }

    /// Port of the `cmd_playlist` method.
    pub fn cmd_playlist(&self, username: &str, name: Option<&str>, page: i64) -> String {
        let mut pm = self.playlist_manager.lock().unwrap();
        match name {
            None => {
                let playlists = pm.get_user_playlists(username);
                if playlists.is_empty() {
                    return "📭 You don't have any playlists.".to_string();
                }
                let mut lines = vec![format!("📋 Your playlists ({}):", playlists.len())];
                for p in &playlists {
                    lines.push(format!("  • {} ({} songs)", p.name, p.songs.len()));
                }
                lines.join("\n")
            }
            Some(nome) => {
                let songs = pm.get_playlist_songs(username, nome);
                if songs.is_empty() {
                    return format!("❌ Playlist '{nome}' not found or empty.");
                }
                let songs_per_page = 8;
                let total_pages = songs.len().div_ceil(songs_per_page);
                let mut page = page.max(1);
                if page > total_pages as i64 {
                    page = total_pages as i64;
                }
                let start = ((page - 1) as usize) * songs_per_page;
                let end = (start + songs_per_page).min(songs.len());
                let page_songs = &songs[start..end];
                let mut lines = vec![format!("🎵 Playlist '{nome}' ({page}/{total_pages}):")];
                for (i, song) in (1..).zip(page_songs.iter()) {
                    let global_i = (start + i) as i64;
                    lines.push(format!("  {global_i}. {}", song.query));
                }
                lines.join("\n")
            }
        }
    }

    /// Port of the `cmd_add` method.
    pub fn cmd_add(
        &self,
        username: &str,
        name: &str,
        query: &str,
        file_path: &str,
        original_user: &str,
    ) -> String {
        let success = self.playlist_manager.lock().unwrap().add_song_to_playlist(
            username,
            name,
            query,
            file_path,
            original_user,
        );
        if success {
            format!("✅ Song added to '{name}'")
        } else {
            format!("❌ Playlist '{name}' not found.")
        }
    }

    /// Port of the `cmd_remove` method.
    pub fn cmd_remove(&self, username: &str, name: &str, index_or_name: &str) -> String {
        let success = self
            .playlist_manager
            .lock()
            .unwrap()
            .remove_song_from_playlist(username, name, index_or_name);
        if success {
            "✅ Song removed from playlist.".to_string()
        } else {
            format!("❌ Unable to remove the song from '{name}'.")
        }
    }

    /// Port of the `cmd_move` method.
    pub fn cmd_move(&self, username: &str, name: &str, num1: &str, num2: &str) -> String {
        let success = self
            .playlist_manager
            .lock()
            .unwrap()
            .swap_songs_in_playlist(username, name, num1, num2);
        if success {
            "✅ Songs swapped successfully.".to_string()
        } else {
            format!("❌ Unable to swap songs in '{name}'.")
        }
    }

    /// Port of the `cmd_clear` method.
    pub fn cmd_clear(&self, username: &str, name: &str) -> String {
        let success = self
            .playlist_manager
            .lock()
            .unwrap()
            .clear_playlist(username, name);
        if success {
            "✅ Playlist cleared.".to_string()
        } else {
            format!("❌ Playlist '{name}' not found.")
        }
    }

    /// Port of the `cmd_pump` method.
    pub fn cmd_pump(
        &self,
        username: &str,
        playlist_name: Option<&str>,
        n: usize,
        channel_id: &str,
    ) -> String {
        let mut playlist_name: Option<String> = playlist_name.map(|s| s.to_string());
        if playlist_name.is_none() {
            let playlists = self
                .playlist_manager
                .lock()
                .unwrap()
                .get_user_playlists(username);
            if playlists.is_empty() {
                return "📭 You don't have playlists. Use !pompa <playlist_name> [n].".to_string();
            }
            if playlists.len() == 1 {
                playlist_name = Some(playlists[0].name.clone());
            } else {
                let mut lines = vec!["🎯 You have multiple playlists. Specify a name:".to_string()];
                for p in &playlists {
                    lines.push(format!("  • {}", p.name));
                }
                return lines.join("\n");
            }
        }
        let playlist_name = playlist_name.unwrap();

        let (songs, error_msg, _still_in_queue) = self
            .playlist_manager
            .lock()
            .unwrap()
            .pompa_songs(username, &playlist_name, n);

        if !error_msg.is_empty() {
            return error_msg;
        }
        if songs.is_empty() {
            return format!("❌ Playlist '{playlist_name}' not found or empty.");
        }

        let mut queued = vec![];
        let mut removed_queries = vec![];
        for song in songs {
            let path = self.music_downloader.download(&song.query).ok().flatten();
            if path.is_none() {
                self.playlist_manager
                    .lock()
                    .unwrap()
                    .remove_song_from_playlist(username, &playlist_name, &song.query);
                removed_queries.push(song.query.clone());
            } else if let Some(path) = path {
                if song.file_path == "unknown" || song.file_path != path {
                    self.playlist_manager.lock().unwrap().update_song_file_path(
                        username,
                        &playlist_name,
                        &song.query,
                        &path,
                    );
                }
                let request_id = {
                    let mut rq = self.request_queue.lock().unwrap();
                    rq.next_request_id()
                };
                let request = SongRequest {
                    query: path.clone(),
                    username: username.to_string(),
                    channel_id: channel_id.to_string(),
                    request_id,
                    added_at: None,
                    resolved_title: None,
                    resolved_duration: None,
                    resolved_file: None,
                    resolved_url: None,
                };
                self.request_queue.lock().unwrap().put(request);
                queued.push(song);
            }
        }

        if queued.is_empty() {
            let mut msg = format!("No songs available in '{playlist_name}'.");
            if !removed_queries.is_empty() {
                msg += &format!(
                    " Removed {} unavailable song(s): {}",
                    removed_queries.len(),
                    removed_queries.join(", ")
                );
            }
            return format!("❌ {msg}");
        }

        let mut lines = vec![format!(
            "🚰 Pumped {} songs from '{playlist_name}':",
            queued.len()
        )];
        for (i, song) in (1..).zip(queued.iter()) {
            lines.push(format!(
                "  {i}. {} (@{})",
                song.query, song.username_original
            ));
        }
        if !removed_queries.is_empty() {
            lines.push(format!(
                "🗑️ Removed {} unavailable song(s): {}",
                removed_queries.len(),
                removed_queries.join(", ")
            ));
        }
        lines.join("\n")
    }
}

/// Port of the `AdminCommands`.
pub struct AdminCommands {
    admin_handler: Arc<Mutex<AdminHandler>>,
    audio_player: Arc<crate::audio_player::AudioPlayer>,
    request_queue: Arc<Mutex<RequestQueue>>,
    music_downloader: Arc<MusicDownloader>,
}

impl AdminCommands {
    /// Creates a new `AdminCommands`.
    pub fn new(
        admin_handler: Arc<Mutex<AdminHandler>>,
        audio_player: Arc<crate::audio_player::AudioPlayer>,
        request_queue: Arc<Mutex<RequestQueue>>,
        music_downloader: Arc<MusicDownloader>,
    ) -> Self {
        Self {
            admin_handler,
            audio_player,
            request_queue,
            music_downloader,
        }
    }

    /// Port of the `cmd_blacklist` method.
    pub fn cmd_blacklist(&self, target_user: &str) -> String {
        if self
            .admin_handler
            .lock()
            .unwrap()
            .add_blacklist(target_user)
        {
            format!("🚫 {target_user} added to blacklist.")
        } else {
            format!("❌ {target_user} is already on the blacklist.")
        }
    }

    /// Port of the `cmd_unblacklist` method.
    pub fn cmd_unblacklist(&self, target_user: &str) -> String {
        if self
            .admin_handler
            .lock()
            .unwrap()
            .remove_blacklist(target_user)
        {
            format!("✅ {target_user} removed from blacklist.")
        } else {
            format!("❌ {target_user} was not on the blacklist.")
        }
    }

    /// Port of the `cmd_blacklist_list` method.
    pub fn cmd_blacklist_list(&self) -> String {
        let users = self.admin_handler.lock().unwrap().get_blacklist_list();
        if users.is_empty() {
            return "📭 Blacklist is empty.".to_string();
        }
        let mut lines = vec![format!("🚫 Blacklist ({} users):", users.len())];
        for user in &users {
            lines.push(format!("  • {user}"));
        }
        lines.join("\n")
    }

    /// Port of the `cmd_skip` method.
    pub fn cmd_skip(&self) -> String {
        if !self.audio_player.is_playing() {
            return "❌ No song currently playing to skip.".to_string();
        }
        self.audio_player.stop();
        "⏭️ Song skipped!".to_string()
    }

    /// Port of the `cmd_remove_queue` method.
    pub fn cmd_remove_queue(&self, position: &str) -> String {
        let pos: i64 = match position.parse() {
            Ok(p) => p,
            Err(_) => return "❌ Use !rimuovi_coda <number> (e.g.: !rimuovi_coda 3)".to_string(),
        };
        if pos < 1 {
            return "❌ Position must be a positive number (minimum 1).".to_string();
        }
        let rq = self.request_queue.lock().unwrap();
        let items = rq.get_items(1000);
        if pos as usize > items.len() {
            return format!(
                "❌ Invalid position. The queue only has {} songs.",
                items.len()
            );
        }
        drop(rq);
        let removed = self
            .request_queue
            .lock()
            .unwrap()
            .remove_by_index((pos - 1) as usize);
        let removed = match removed {
            Some(r) => r,
            None => return format!("❌ Unable to remove position {pos}."),
        };
        let title = removed.query.clone();
        let song_info = self.music_downloader.get_song_info(&removed.query);
        let title = song_info
            .as_ref()
            .and_then(|s| s.get("title"))
            .and_then(|t| t.as_str())
            .unwrap_or(&title)
            .to_string();
        format!("🗑️ Removed **{title}** from queue (position {pos})")
    }

    /// Port of the `cmd_clear_queue` method.
    pub fn cmd_clear_queue(&self) -> String {
        let count = self.request_queue.lock().unwrap().get_items(1000).len();
        if count == 0 {
            return "📭 The queue is already empty.".to_string();
        }
        self.request_queue.lock().unwrap().clear();
        format!("🗑️ Queue cleared: **{count}** songs removed")
    }

    /// Port of the `cmd_delete` method.
    pub fn cmd_delete(&self, query: &str) -> String {
        let filepath = match self.music_downloader.find_matching_file(query) {
            Some(f) => f,
            None => return format!("❌ No file found matching '{query}' in downloads."),
        };
        let filename = std::path::Path::new(&filepath)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        match std::fs::remove_file(&filepath) {
            Ok(_) => format!("🗑️ Deleted **{filename}** from downloads."),
            Err(e) => format!("❌ Failed to delete file: {e}"),
        }
    }

    /// Port of the `cmd_trust_channel` method.
    pub fn cmd_trust_channel(&self, query_or_url: &str) -> String {
        let result = self
            .music_downloader
            .resolve_channel_from_query(query_or_url);
        let result = match result {
            Some(r) => r,
            None => return format!(
                "❌ Channel not found for '{query_or_url}'. Try with a YouTube video URL or the channel name."
            ),
        };
        let channel_id = result
            .get("channel_id")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        let channel_name = result
            .get("channel_name")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        if self
            .admin_handler
            .lock()
            .unwrap()
            .add_trusted_channel(&channel_id, &channel_name)
        {
            format!("✅ Channel **{channel_name}** ({channel_id}) added to the trusted channels whitelist.")
        } else {
            format!("ℹ️ Channel **{channel_name}** is already in the trusted channels whitelist.")
        }
    }

    /// Port of the `cmd_untrust_channel` method.
    pub fn cmd_untrust_channel(&self, channel_id: &str) -> String {
        let channels_before = self.admin_handler.lock().unwrap().get_trusted_channels();
        let channel_name = channels_before
            .get(channel_id)
            .cloned()
            .unwrap_or_else(|| channel_id.to_string());
        if self
            .admin_handler
            .lock()
            .unwrap()
            .remove_trusted_channel(channel_id)
        {
            format!("✅ Channel **{channel_name}** ({channel_id}) removed from the trusted channels whitelist.")
        } else {
            format!("❌ Channel `{channel_id}` was not in the trusted channels whitelist.")
        }
    }

    /// Port of the `cmd_trusted_channels_list` method.
    pub fn cmd_trusted_channels_list(&self) -> String {
        let channels = self.admin_handler.lock().unwrap().get_trusted_channels();
        if channels.is_empty() {
            return "📭 No trusted channels in the whitelist.".to_string();
        }
        let mut lines = vec![format!("🛡️ Trusted channels ({}):", channels.len())];
        for (channel_id, name) in &channels {
            lines.push(format!("  • {name} (`{channel_id}`)"));
        }
        lines.join("\n")
    }
}

/// Port of the `MusicCommands`.
pub struct MusicCommands {
    audio_player: Arc<crate::audio_player::AudioPlayer>,
    request_queue: Arc<Mutex<RequestQueue>>,
    music_downloader: Arc<MusicDownloader>,
    download_dir: String,
    /// Shared bot state (repeat mode, vote-to-skip, last random song).
    bot_state: Arc<Mutex<BotState>>,
    /// Number of votes needed to skip the current song.
    vote_required_count: i64,
}

impl MusicCommands {
    /// Creates a new `MusicCommands`.
    pub fn new(
        audio_player: Arc<crate::audio_player::AudioPlayer>,
        request_queue: Arc<Mutex<RequestQueue>>,
        music_downloader: Arc<MusicDownloader>,
        download_dir: &str,
        bot_state: Arc<Mutex<BotState>>,
        vote_required_count: i64,
    ) -> Self {
        Self {
            audio_player,
            request_queue,
            music_downloader,
            download_dir: download_dir.to_string(),
            bot_state,
            vote_required_count,
        }
    }

    /// `!repeat [N]` — repeats the current song N times (infinite if N<0).
    pub fn cmd_repeat(&self, _username: &str, count: i64) -> String {
        let mut state = self.bot_state.lock().unwrap();
        if count < 0 {
            state.repeat_mode = RepeatMode::Infinite;
            state.repeat_remaining = 0;
            "🔁 Repeat enabled (infinite)".to_string()
        } else if count == 0 {
            state.repeat_mode = RepeatMode::Off;
            state.repeat_remaining = 0;
            "🔁 Repeat mode disabled".to_string()
        } else {
            state.repeat_mode = RepeatMode::Count;
            state.repeat_count = count;
            state.repeat_remaining = count;
            format!("🔁 Repeat enabled ({count} times)")
        }
    }

    /// `!repeat_off` — disables repeat.
    pub fn cmd_repeat_off(&self, username: &str) -> String {
        let mut state = self.bot_state.lock().unwrap();
        state.repeat_mode = RepeatMode::Off;
        state.repeat_remaining = 0;
        tracing::info!("Repeat disabled by @{username}");
        "🔁 Repeat mode disabled".to_string()
    }

    /// `!vote` — vote to skip the current song (needs N voters).
    pub fn cmd_vote(&self, username: &str) -> String {
        if !self.audio_player.is_playing() {
            return "❌ No song is currently playing.".to_string();
        }
        let required = self.vote_required_count as usize;
        let mut state = self.bot_state.lock().unwrap();
        if !state.vote_active {
            return "❌ No song currently accepting votes.".to_string();
        }
        let triggered = state.process_vote(username, required);
        let voter_count = state.vote_skip_voters.len();
        if triggered {
            // Capture the voter list BEFORE resetting (the original cleared it
            // first, which produced an empty list — fixed here).
            let mut voters: Vec<String> = state.vote_skip_voters.iter().cloned().collect();
            voters.sort();
            let voters_list = voters.join(", ");
            state.reset_votes();
            drop(state);
            self.audio_player.stop();
            format!(
                "⏭️ Song skipped! ({required}/{required} votes: {voters_list})"
            )
        } else {
            let remaining = required - voter_count;
            format!(
                "🗳️ Vote registered for @{username} ({voter_count}/{required}). {remaining} more needed."
            )
        }
    }

    /// Port of the `cmd_pause` method.
    pub fn cmd_pause(&self, _username: &str) -> String {
        if !self.audio_player.is_playing() {
            return "❌ No song currently playing.".to_string();
        }
        self.audio_player.pause();
        "⏸️ Playback paused.".to_string()
    }

    /// Port of the `cmd_resume` method.
    pub fn cmd_resume(&self, _username: &str) -> String {
        if !self.audio_player.is_paused() {
            return "❌ No song currently paused.".to_string();
        }
        self.audio_player.resume();
        "▶️ Playback resumed.".to_string()
    }

    /// Port of the `cmd_volume` method.
    pub fn cmd_volume(&self, _username: &str, level: i64) -> String {
        if !(0..=100).contains(&level) {
            return "❌ Volume level must be between 0 and 100.".to_string();
        }
        self.audio_player.set_volume(level as f32 / 100.0);
        format!("🔊 Volume set to {level}%")
    }

    /// Port of the `cmd_next` method.
    pub fn cmd_next(&self, _username: &str) -> String {
        let rq = self.request_queue.lock().unwrap();
        let items = rq.get_items(1);
        if items.is_empty() {
            return "⏭️ No songs in the queue.".to_string();
        }
        let request = items[0].clone();
        drop(rq);
        let title = self
            .music_downloader
            .get_song_info(&request.query)
            .and_then(|s| s.get("title").cloned())
            .and_then(|t| t.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| request.query.clone());
        format!(
            "⏭️ Next song: **{title}** (requested by @{})",
            request.username
        )
    }

    /// Port of the `cmd_duration` method.
    pub fn cmd_duration(&self, _username: &str, query: &str) -> String {
        let song_info = match self.music_downloader.get_song_info(query) {
            Some(s) => s,
            None => return format!("⏱️ Duration of '{query}': not found in local database"),
        };
        let title = song_info
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or(query)
            .to_string();
        let duration_seconds = song_info
            .get("duration")
            .and_then(|d| d.as_i64())
            .unwrap_or(0);
        let duration_str = if duration_seconds > 0 {
            let minutes = duration_seconds / 60;
            let seconds = duration_seconds % 60;
            format!("{minutes}:{seconds:02}")
        } else {
            "N/D".to_string()
        };
        format!("⏱️ **{title}**: {duration_str}")
    }

    /// Port of the `cmd_when` method.
    pub fn cmd_when(&self, username: &str, _channel_id: &str) -> String {
        let rq = self.request_queue.lock().unwrap();
        let items = rq.get_items_owned(50);
        drop(rq);
        let user_position = items.iter().position(|r| r.username == username);
        let user_position = match user_position {
            Some(p) => p,
            None => return "❌ You don't have any songs in the queue.".to_string(),
        };
        let user_request = &items[user_position];
        let avg_duration_seconds = 4 * 60;
        let estimated_seconds = user_position as i64 * avg_duration_seconds;
        let time_str = if estimated_seconds >= 3600 {
            let hours = estimated_seconds / 3600;
            let remaining_minutes = (estimated_seconds % 3600) / 60;
            format!("{hours}:{remaining_minutes:02}")
        } else {
            let minutes = estimated_seconds / 60;
            let seconds = estimated_seconds % 60;
            format!("{minutes}:{seconds:02}")
        };
        let title = self
            .music_downloader
            .get_song_info(&user_request.query)
            .and_then(|s| s.get("title").cloned())
            .and_then(|t| t.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| user_request.query.clone());
        if user_position == 0 {
            format!("🕐 Your next song (**'{title}'**) will play **now!**")
        } else {
            format!(
                "🕐 Your next song (**'{title}'**) will play in about {time_str} ({user_position} songs)"
            )
        }
    }

    /// Port of the `cmd_random` method.
    pub fn cmd_random(&self, username: &str, n: i64) -> String {
        let download_dir = self.download_dir.clone();
        let files = match std::fs::read_dir(&download_dir) {
            Ok(f) => f,
            Err(_) => return "❌ Unable to read the music library.".to_string(),
        };
        let audio_files: Vec<String> = files
            .filter_map(|f| f.ok())
            .map(|f| f.file_name().to_string_lossy().to_string())
            .filter(|name| {
                let lower = name.to_lowercase();
                lower.ends_with(".mp3") || lower.ends_with(".wav") || lower.ends_with(".m4a")
            })
            .collect();
        if audio_files.is_empty() {
            return "📭 No songs downloaded in the library. Download something first with !sr!"
                .to_string();
        }
        // Avoid repeating the same song twice in a row.
        let last_song = {
            let state = self.bot_state.lock().unwrap();
            state.last_random_song.clone()
        };
        let available: Vec<String> = if let Some(last) = last_song {
            audio_files.into_iter().filter(|f| f != &last).collect()
        } else {
            audio_files
        };
        let count = (n.min(available.len() as i64)).max(0) as usize;
        if count == 0 {
            return "📭 Library empty or no tracks available.".to_string();
        }
        // Random sample without replacement (matches Python's random.sample).
        let mut rng = rand::thread_rng();
        let mut pool = available;
        let mut selected: Vec<String> = Vec::with_capacity(count);
        for _ in 0..count {
            let idx = rng.gen_range(0..pool.len());
            selected.push(pool.remove(idx));
        }
        for song_file in &selected {
            // Use the queue's request counter (matches the original, which
            // reads request_queue._request_counter).
            let request_id = self.request_queue.lock().unwrap().next_request_id();
            let full_path = format!("{download_dir}/{song_file}");
            let request = SongRequest {
                query: full_path,
                username: username.to_string(),
                channel_id: String::new(),
                request_id,
                added_at: None,
                resolved_title: None,
                resolved_duration: None,
                resolved_file: None,
                resolved_url: None,
            };
            self.request_queue.lock().unwrap().put(request);
            // Update tracking to avoid consecutive repetitions.
            self.bot_state
                .lock()
                .unwrap()
                .last_random_song = Some(song_file.clone());
        }
        let song_names: Vec<String> = selected
            .iter()
            .map(|f| {
                f.rsplit_once('.')
                    .map(|(stem, _)| stem.to_string())
                    .unwrap_or_else(|| f.clone())
            })
            .collect();
        if n == 1 {
            format!("🎲 Random song from library: **{}**", song_names[0])
        } else {
            let mut lines = vec![format!("🎲 {count} random songs from library:")];
            for (i, name) in song_names.iter().enumerate() {
                lines.push(format!("  {}. {name}", i + 1));
            }
            lines.join("\n")
        }
    }

    /// Port of the `cmd_ops` method.
    pub fn cmd_ops(&self, username: &str) -> String {
        let mut rq = self.request_queue.lock().unwrap();
        let items = rq.get_items_owned(1000);
        let pos = items.iter().rposition(|r| r.username == username);
        let pos = match pos {
            Some(p) => p,
            None => return "❌ You don't have any songs in the queue.".to_string(),
        };
        let removed = rq.remove_by_index(pos);
        let removed = match removed {
            Some(r) => r,
            None => return "❌ You don't have any songs in the queue.".to_string(),
        };
        drop(rq);
        let title = if let Some(t) = removed.resolved_title.clone() {
            t
        } else {
            self.music_downloader
                .get_song_info(&removed.query)
                .and_then(|s| s.get("title").cloned())
                .and_then(|t| t.as_str().map(|s| s.to_string()))
                .unwrap_or_else(|| removed.query.clone())
        };
        format!("🗑️ Removed **{title}** from the queue (your last song).")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cmd_help_no_command() {
        let uc = UtilityCommands::new(None, None, "1.0.0".to_string());
        let help = uc.cmd_help("");
        assert_eq!(help.len(), 3);
        assert!(help[0].contains("MUSIC"));
    }

    #[test]
    fn test_cmd_help_specific() {
        let uc = UtilityCommands::new(None, None, "1.0.0".to_string());
        let help = uc.cmd_help("sr");
        assert_eq!(help.len(), 1);
        assert!(help[0].contains("sr"));
    }

    #[test]
    fn test_cmd_help_not_found() {
        let uc = UtilityCommands::new(None, None, "1.0.0".to_string());
        let help = uc.cmd_help("nonexistent");
        assert!(help[0].contains("not found"));
    }

    #[test]
    fn test_cmd_version() {
        let uc = UtilityCommands::new(None, None, "2.0.0".to_string());
        assert_eq!(uc.cmd_version(), "🔧 Twitch Song Request Bot v2.0.0");
    }

    #[test]
    fn test_cmd_queue_info_no_queue() {
        let uc = UtilityCommands::new(None, None, "1.0.0".to_string());
        assert_eq!(
            uc.cmd_queue_info("channel"),
            "❌ Unable to access the queue."
        );
    }
}
