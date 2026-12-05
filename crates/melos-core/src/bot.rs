//! Port of `SongRequestBot` from `main/main_core.py`.
//!
//! The main bot that ties everything together: handles `!sr` requests
//! (search-first, queue-second), processes the queue with repeat logic, plays
//! random songs when idle, and supports vote-to-skip and clean shutdown.
//!
//! Fidelity notes vs the original (asyncio-based):
//! - Blocking work (yt-dlp download, rodio playback) runs in
//!   `tokio::task::spawn_blocking`, the Rust equivalent of the original's
//!   `run_in_executor`.
//! - The original's `RequestQueue.get()` waits up to 1s; here the queue is
//!   synchronous, so the idle branch waits 1s before playing a random song to
//!   preserve the same "grace period" for a just-arrived request.
//! - The original mutates `request.resolved_title`/`resolved_duration` inside
//!   `_process_request` to backfill metadata; here the request is borrowed
//!   immutably, so the backfilled values are computed into local variables
//!   (they only affect the Now Playing line and analytics, never the queue).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rand::Rng;

use crate::admin_handler::AdminHandler;
use crate::audio_player::AudioPlayer;
use crate::chat_message::ChatMessage;
use crate::command_processor::CommandProcessor;
use crate::music_downloader::MusicDownloader;
use crate::state::{BotState, RepeatMode};
use crate::twitch_handler::{SongRequestHandler, TwitchHandler};
use crate::{Analytics, DuplicateCache, PersistedSong, QueuePersistence, RequestQueue, SongRequest};

/// The main bot for music requests.
pub struct SongRequestBot {
    pub music_downloader: Arc<MusicDownloader>,
    pub audio_player: Arc<AudioPlayer>,
    pub twitch_handler: Arc<TwitchHandler>,
    pub chat_message: Arc<ChatMessage>,
    pub admin_handler: Option<Arc<std::sync::Mutex<AdminHandler>>>,
    pub request_queue: Arc<std::sync::Mutex<RequestQueue>>,
    pub duplicate_cache: Arc<std::sync::Mutex<DuplicateCache>>,
    pub queue_persistence: QueuePersistence,
    pub analytics: Option<Arc<std::sync::Mutex<Analytics>>>,
    pub bot_state: Arc<std::sync::Mutex<BotState>>,
    pub command_processor: Option<Arc<CommandProcessor>>,

    running: AtomicBool,
    shutdown_flag: Arc<AtomicBool>,
    /// Set when cleanup (queue persistence, disconnect) has finished. The
    /// original waits for its shutdown task to complete before `run()`
    /// returns; this flag is the Rust equivalent.
    shutdown_complete: AtomicBool,
    download_dir: String,
    target_channel: String,
    precheck_timeout: i64,
    vote_required_count: i64,
}

impl SongRequestBot {
    /// Initializes the bot.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        music_downloader: Arc<MusicDownloader>,
        audio_player: Arc<AudioPlayer>,
        twitch_handler: Arc<TwitchHandler>,
        chat_message: Arc<ChatMessage>,
        admin_handler: Option<Arc<std::sync::Mutex<AdminHandler>>>,
        queue_max_size: i64,
        download_dir: String,
        target_channel: String,
        precheck_timeout: i64,
        vote_required_count: i64,
    ) -> Self {
        Self {
            music_downloader,
            audio_player,
            twitch_handler,
            chat_message,
            admin_handler,
            request_queue: Arc::new(std::sync::Mutex::new(RequestQueue::new(
                queue_max_size.max(1) as usize,
            ))),
            duplicate_cache: Arc::new(std::sync::Mutex::new(DuplicateCache::new(100))),
            queue_persistence: QueuePersistence::with_default_file(),
            analytics: None,
            bot_state: Arc::new(std::sync::Mutex::new(BotState::new())),
            command_processor: None,
            running: AtomicBool::new(false),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
            shutdown_complete: AtomicBool::new(false),
            download_dir,
            target_channel,
            precheck_timeout,
            vote_required_count,
        }
    }

    /// Attaches the analytics store (the original sets `bot.analytics` after
    /// construction).
    pub fn set_analytics(&mut self, analytics: Arc<std::sync::Mutex<Analytics>>) {
        self.analytics = Some(analytics);
    }

    /// Attaches the command processor (the original sets
    /// `bot.command_processor` after construction).
    pub fn set_command_processor(&mut self, processor: Arc<CommandProcessor>) {
        self.command_processor = Some(processor);
    }

    /// Attaches the shared [`BotState`] so the bot and the command layer
    /// read/write the same instance (repeat mode, votes). The original keeps
    /// this state on the bot instance itself; the Rust port shares it via
    /// `Arc<Mutex<BotState>>`.
    pub fn set_bot_state(&mut self, state: Arc<std::sync::Mutex<BotState>>) {
        self.bot_state = state;
    }

    // ── Song request flow ────────────────────────────────────────────────────

    /// Handles a music request (search FIRST, queue SECOND).
    async fn handle_song_request_inner(&self, query: &str, username: &str, channel_id: &str) {
        // Block blacklisted users from requesting songs.
        if let Some(admin) = &self.admin_handler {
            if admin.lock().unwrap().is_blacklisted(username) {
                self.chat_message
                    .send_public(
                        channel_id,
                        &format!("🚫 @{username} is blacklisted and cannot request songs."),
                    )
                    .await;
                return;
            }
        }

        if let Some(analytics) = &self.analytics {
            analytics.lock().unwrap().record_request(username, query);
        }

        // ── 1) Precheck: local database, then online (no download) ──
        let downloader = self.music_downloader.clone();
        let q = query.to_string();
        let precheck_result = tokio::time::timeout(
            Duration::from_secs(self.precheck_timeout.max(1) as u64),
            tokio::task::spawn_blocking(move || downloader.precheck(&q)),
        )
        .await;

        let result = match precheck_result {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                tracing::error!("Precheck failed for '{query}' from @{username}: {e}");
                self.chat_message
                    .send_error(
                        channel_id,
                        username,
                        &format!("Search failed for '{query}'. Nothing was added, try again later."),
                    )
                    .await;
                return;
            }
            Err(_) => {
                tracing::error!(
                    "Precheck timed out after {}s for '{query}' from @{username}",
                    self.precheck_timeout
                );
                self.chat_message
                    .send_error(
                        channel_id,
                        username,
                        &format!("Search timed out for '{query}'. Nothing was added, try again later."),
                    )
                    .await;
                return;
            }
        };

        // ── 2) Song not found or rejected: clear message, NOT queued ──
        let status = result.get("status").and_then(|s| s.as_str()).unwrap_or("");
        if status != "local" && status != "ok" {
            let error = result.get("error").and_then(|e| e.as_str()).unwrap_or("");
            tracing::info!(
                "Request rejected by precheck ({status}): '{query}' from @{username}"
            );
            self.chat_message.send_error(channel_id, username, error).await;
            return;
        }

        // ── 3) Song found: proceed normally, keep resolved metadata ──
        let mut request = {
            let mut state = self.bot_state.lock().unwrap();
            let id = state.request_counter;
            state.request_counter += 1;
            SongRequest {
                query: query.to_string(),
                username: username.to_string(),
                channel_id: channel_id.to_string(),
                request_id: id,
                added_at: None,
                resolved_title: None,
                resolved_duration: None,
                resolved_file: None,
                resolved_url: None,
            }
        };
        request.resolved_title = result
            .get("title")
            .and_then(|t| t.as_str())
            .map(|s| s.to_string());
        request.resolved_duration = result.get("duration").and_then(|d| d.as_i64());
        if status == "local" {
            request.resolved_file = result
                .get("file_path")
                .and_then(|f| f.as_str())
                .map(|s| s.to_string());
        } else {
            request.resolved_url = result
                .get("url")
                .and_then(|u| u.as_str())
                .map(|s| s.to_string());
        }

        let success = self.request_queue.lock().unwrap().put(request.clone());
        if !success {
            self.chat_message
                .send_error(channel_id, username, "Queue full, try again later.")
                .await;
            return;
        }

        let position = self.request_queue.lock().unwrap().qsize();
        let display_title = request
            .resolved_title
            .clone()
            .unwrap_or_else(|| query.to_string());
        tracing::info!(
            "Request added to queue: {query} → {display_title} (from @{username})"
        );

        self.chat_message
            .send_public(
                channel_id,
                &format!("✅ Added **{display_title}** to queue at position {position}"),
            )
            .await;

        self.persist_queue().await;
    }

    /// Converts the current queue to JSON and saves it.
    async fn persist_queue(&self) {
        let items = self.request_queue.lock().unwrap().get_all_items_owned();
        let songs: Vec<PersistedSong> = items.iter().map(|s| PersistedSong::from(s)).collect();
        self.queue_persistence.save(&songs);
    }

    /// Restores the queue from file on startup.
    async fn load_persisted_queue(&self) {
        let songs = self.queue_persistence.load();
        let mut queue = self.request_queue.lock().unwrap();
        for song_data in songs {
            let request: SongRequest = SongRequest::from(&song_data);
            tracing::info!("🔄 Restored from persistence: {}", request.query);
            if !queue.put(request) {
                tracing::warn!("Queue full during restore");
                break;
            }
        }
    }

    // ── Playback ─────────────────────────────────────────────────────────────

    /// Plays an audio file and sends the playback notification. Returns
    /// `true` when no error occurred (a stopped song still counts as
    /// "played", matching the original).
    async fn play_audio_file(
        &self,
        channel_id: &str,
        file_path: &str,
        notification_text: Option<&str>,
    ) -> bool {
        if let Some(n) = notification_text {
            self.chat_message.send_now_playing(channel_id, n).await;
        }
        let player = self.audio_player.clone();
        let path = file_path.to_string();
        let path_for_err = path.clone();
        let result = tokio::task::spawn_blocking(move || {
            let p = std::path::Path::new(&path);
            if !p.exists() {
                return false;
            }
            player.play(p)
        })
        .await;
        match result {
            Ok(_) => true,
            Err(e) => {
                tracing::error!("Error playing '{path_for_err}': {e}");
                false
            }
        }
    }

    /// Processes a single request: resolves the file (cache / precheck /
    /// download) and plays it.
    async fn process_request(&self, request: &SongRequest) -> bool {
        if self.request_queue.lock().unwrap().is_processing() {
            tracing::warn!(
                "Already processing, request ignored: '{}' from @{}",
                request.query,
                request.username
            );
            self.chat_message
                .send_error(
                    &request.channel_id,
                    &request.username,
                    "A song is already playing. Try again later.",
                )
                .await;
            return false;
        }
        self.request_queue.lock().unwrap().set_processing(true);
        tracing::info!(
            "Processing: '{}' from @{}",
            request.query,
            request.username
        );

        let mut file_path: Option<String> = None;

        // Check the duplicate cache first.
        if let Some((path, _)) = self.duplicate_cache.lock().unwrap().get(&request.query) {
            if std::path::Path::new(path).exists() {
                tracing::info!(
                    "Song already downloaded, using cache: '{}'",
                    request.query
                );
                file_path = Some(path.clone());
            } else {
                tracing::warn!(
                    "Cached file not found on disk, re-downloading: '{}'",
                    request.query
                );
                self.duplicate_cache.lock().unwrap().remove(&request.query);
            }
        }

        // Precheck already found the exact local file: use it directly.
        if file_path.is_none() {
            if let Some(ref rf) = request.resolved_file {
                if std::path::Path::new(rf).exists() {
                    file_path = Some(rf.clone());
                }
            }
        }

        // Otherwise download (using the precheck-resolved URL if available).
        if file_path.is_none() {
            let download_target = request
                .resolved_url
                .clone()
                .unwrap_or_else(|| request.query.clone());
            let downloader = self.music_downloader.clone();
            let result =
                tokio::task::spawn_blocking(move || downloader.download(&download_target)).await;

            match result {
                Ok(Ok(Some(p))) => {
                    file_path = Some(p.clone());
                    // Use the disk filename as normalized cache key.
                    let cache_key = std::path::Path::new(&p)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    self.duplicate_cache
                        .lock()
                        .unwrap()
                        .add(&cache_key, &p, &request.username);
                }
                Ok(Ok(None)) => {
                    tracing::warn!(
                        "Download failed (no file) for '{}' from @{}",
                        request.query,
                        request.username
                    );
                    self.chat_message
                        .send_error(
                            &request.channel_id,
                            &request.username,
                            "Unable to download the song. Try again later.",
                        )
                        .await;
                    self.request_queue.lock().unwrap().set_processing(false);
                    return false;
                }
                Ok(Err(e)) => {
                    tracing::warn!(
                        "Download error for '{}' from @{}: {}",
                        request.query,
                        request.username,
                        e
                    );
                    self.chat_message
                        .send_error(&request.channel_id, &request.username, &e.to_string())
                        .await;
                    self.request_queue.lock().unwrap().set_processing(false);
                    return false;
                }
                Err(e) => {
                    tracing::error!(
                        "Exception downloading '{}' from @{}: {e}",
                        request.query,
                        request.username
                    );
                    self.chat_message
                        .send_error(
                            &request.channel_id,
                            &request.username,
                            "Error during download. Try again later.",
                        )
                        .await;
                    self.request_queue.lock().unwrap().set_processing(false);
                    return false;
                }
            }
        }

        // Backfill metadata from the file on disk when missing (local copy —
        // the request is borrowed immutably, so we compute locally).
        let resolved_title: String = request
            .resolved_title
            .clone()
            .or_else(|| {
                file_path.as_ref().and_then(|fp| {
                    std::path::Path::new(fp)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                })
            })
            .unwrap_or_else(|| request.query.clone());
        let _resolved_duration = request.resolved_duration.or_else(|| {
            file_path
                .as_ref()
                .and_then(|fp| self.music_downloader.get_local_file_duration(fp))
        });

        // Reset votes for the new song.
        {
            let mut state = self.bot_state.lock().unwrap();
            state.reset_votes();
            state.vote_active = true;
        }

        let notification = format!("{} - @{}", resolved_title, request.username);
        let success = self
            .play_audio_file(
                &request.channel_id,
                file_path.as_deref().unwrap_or(""),
                Some(&notification),
            )
            .await;

        if !success {
            tracing::error!(
                "Playback failed for '{}' from @{}",
                request.query,
                request.username
            );
            self.chat_message
                .send_error(
                    &request.channel_id,
                    &request.username,
                    "Error during playback. Try again later.",
                )
                .await;
        }

        if success {
            if let Some(analytics) = &self.analytics {
                analytics
                    .lock()
                    .unwrap()
                    .record_play(&request.username, &resolved_title);
            }
        }

        self.request_queue.lock().unwrap().set_processing(false);
        success
    }

    /// Check repeat state after playback. Returns `true` if the song should
    /// replay.
    fn should_repeat(&self, success: bool, song_name: &str) -> bool {
        let mut state = self.bot_state.lock().unwrap();
        if !success {
            if state.repeat_mode != RepeatMode::Off {
                tracing::warn!("Playback failed, disabling repeat");
                state.repeat_mode = RepeatMode::Off;
                state.repeat_remaining = 0;
            }
            return false;
        }
        match state.repeat_mode {
            RepeatMode::Infinite => {
                tracing::info!("🔁 INFINITE repeat: repeating '{song_name}'");
                true
            }
            RepeatMode::Count => {
                state.repeat_remaining -= 1;
                if state.repeat_remaining > 0 {
                    tracing::info!(
                        "🔁 Repeat ({}/{}): repeating '{song_name}'",
                        state.repeat_remaining,
                        state.repeat_count
                    );
                    true
                } else {
                    state.repeat_mode = RepeatMode::Off;
                    tracing::info!("🔁 Repeat ended after {} times", state.repeat_count);
                    false
                }
            }
            RepeatMode::Off => false,
        }
    }

    // ── Queue processor ──────────────────────────────────────────────────────

    /// Continuously processes the request queue.
    pub async fn queue_processor(&self) {
        // Wait until the Twitch connection is ready before processing the
        // queue, so chat announcements aren't lost (the connection takes a few
        // seconds). Bail out early if shutting down.
        while !self.shutdown_flag.load(Ordering::SeqCst)
            && !self.twitch_handler.is_connected()
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        while !self.shutdown_flag.load(Ordering::SeqCst)
            || self.request_queue.lock().unwrap().qsize() > 0
        {
            if self.shutdown_flag.load(Ordering::SeqCst) {
                while self.request_queue.lock().unwrap().qsize() > 0 {
                    let req = self.request_queue.lock().unwrap().get();
                    if let Some(r) = req {
                        tracing::info!("Queue drained: {}", r.query);
                    } else {
                        break;
                    }
                }
                break;
            }

            let request = self.request_queue.lock().unwrap().get();
            if let Some(req) = request {
                self.process_with_repeat(&req).await;
            } else if !self.shutdown_flag.load(Ordering::SeqCst) {
                // Queue empty: wait up to 1s for a new request (mimics the
                // original's get() timeout), then play a random song.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let req = self.request_queue.lock().unwrap().get();
                if let Some(r) = req {
                    self.process_with_repeat(&r).await;
                } else {
                    self.play_random_song().await;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Processes one request, replaying it while repeat mode asks for it.
    async fn process_with_repeat(&self, request: &SongRequest) {
        loop {
            let success = self.process_request(request).await;
            if !self.should_repeat(success, &request.query) {
                self.persist_queue().await;
                break;
            }
        }
    }

    /// Plays a random song from the downloads directory, avoiding the same
    /// song twice in a row.
    async fn play_random_song(&self) {
        let files = match std::fs::read_dir(&self.download_dir) {
            Ok(f) => f,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                return;
            }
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
            tokio::time::sleep(Duration::from_secs(1)).await;
            return;
        }

        let last_song = {
            let state = self.bot_state.lock().unwrap();
            state.last_random_song.clone()
        };
        let available: Vec<String> = if let Some(last) = last_song {
            let filtered: Vec<String> = audio_files
                .iter()
                .filter(|f| f.as_str() != last.as_str())
                .cloned()
                .collect();
            if filtered.is_empty() {
                audio_files
            } else {
                filtered
            }
        } else {
            audio_files
        };

        let idx = random_index(available.len());
        let selected = available[idx].clone();
        let random_file = format!("{}/{}", self.download_dir, selected);
        let song_name = selected
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| selected.clone());

        {
            let mut state = self.bot_state.lock().unwrap();
            state.reset_votes();
            state.vote_active = true;
        }

        let notification = format!("Playing random: {song_name}");
        let mut success = self
            .play_audio_file(&self.target_channel, &random_file, Some(&notification))
            .await;
        while self.should_repeat(success, &song_name) {
            success = self
                .play_audio_file(&self.target_channel, &random_file, Some(&notification))
                .await;
        }

        if success {
            if let Some(analytics) = &self.analytics {
                analytics.lock().unwrap().record_play("random", &song_name);
            }
        }
        self.bot_state.lock().unwrap().last_random_song = Some(selected);
    }

    // ── Skip / vote ──────────────────────────────────────────────────────────

    /// Stops current playback to move to the next.
    pub fn skip_current_song(&self) -> bool {
        if !self.audio_player.is_playing() {
            return false;
        }
        self.audio_player.stop();
        self.bot_state.lock().unwrap().reset_votes();
        true
    }

    /// Registers a vote to skip the currently playing song. Returns `true` if
    /// the required number of votes was reached.
    pub fn process_vote(&self, username: &str) -> bool {
        self.bot_state
            .lock()
            .unwrap()
            .process_vote(username, self.vote_required_count as usize)
    }

    /// Resets vote tracking for a new song.
    pub fn reset_votes(&self) {
        self.bot_state.lock().unwrap().reset_votes();
    }

    // ── Run / shutdown ───────────────────────────────────────────────────────

    /// Starts the bot: loads the persisted queue and connects to Twitch, then
    /// blocks until shutdown is requested. The queue-processor task is
    /// spawned by the caller (which owns the `Arc<SongRequestBot>`).
    pub async fn run(&self) {
        self.running.store(true, Ordering::SeqCst);

        self.load_persisted_queue().await;

        if !self.twitch_handler.connect().await {
            tracing::error!("Unable to connect to Twitch");
            return;
        }

        tracing::info!("Bot active on channel @{}", self.target_channel);
        tracing::info!("Listening for !sr commands... (Ctrl+C to exit)");

        while !self.shutdown_flag.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // The shutdown flag means "stop accepting new work", not "cleanup
        // finished". Wait for the shutdown task to complete its cleanup
        // (queue persistence, disconnect) before returning — mirrors the
        // original's `await self._shutdown_task`.
        while !self.shutdown_complete.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Stops the bot cleanly.
    pub async fn shutdown(&self) {
        // Guard against duplicate requests (the original tracks
        // `_shutdown_initiated` and ignores repeats).
        if self.shutdown_flag.swap(true, Ordering::SeqCst) {
            tracing::warn!("Shutdown already in progress, ignoring duplicate request");
            return;
        }
        self.running.store(false, Ordering::SeqCst);
        tracing::info!("Stopping bot...");

        self.audio_player.stop();

        self.persist_queue().await;

        self.twitch_handler.disconnect().await;

        self.shutdown_complete.store(true, Ordering::SeqCst);
        tracing::info!("Bot stopped successfully");
    }

    /// Returns `true` if the bot is running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SongRequestHandler for SongRequestBot {
    async fn handle_song_request(&self, query: &str, username: &str, channel_id: &str) {
        self.handle_song_request_inner(query, username, channel_id).await;
    }
}

/// Picks a random index in `0..len`. Kept as a synchronous helper because
/// `rand::thread_rng()` is not `Send` and must not cross an `await` point.
fn random_index(len: usize) -> usize {
    let mut rng = rand::thread_rng();
    rng.gen_range(0..len)
}