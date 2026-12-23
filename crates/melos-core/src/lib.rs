//! Core stateful logic ported from melos (`main/main_core.py`).
//!
//! This crate ports the pure/stateful pieces of the bot that have no I/O
//! dependencies: [`SongRequest`], [`RequestQueue`], [`DuplicateCache`].
//!
//! Fidelity notes vs the original (asyncio-based):
//! - The original [`RequestQueue`] is an `asyncio.Queue`. This is a synchronous
//!   `VecDeque` port. The original `put` waits up to 5s for a free slot before
//!   rejecting a full queue; here a full queue is rejected immediately
//!   (`put` returns `false`). The original `get` waits up to 1s; here an empty
//!   queue returns `None` immediately.
//! - `task_done` is a no-op here: the synchronous port has no unfinished-task
//!   count (the original used it with `asyncio.Queue.join()`).

use chrono::naive::NaiveDateTime;
use chrono::{Duration, Local};
use indexmap::IndexMap;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub mod admin_handler;
pub mod audio_player;
pub mod bot;
pub mod chat_message;
pub mod command_processor;
pub mod commands;
pub mod config;
pub mod eventsub;
pub mod gateway;
pub mod music_downloader;
pub mod paths;
pub mod state;
pub mod twitch_handler;

/// Represents a song request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SongRequest {
    pub query: String,
    pub username: String,
    pub channel_id: String,
    pub request_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_duration: Option<i64>,
    /// Set by the pre-request precheck (NOT persisted — after a restart the
    /// normal download flow re-resolves everything).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_file: Option<String>,
    /// Set by the pre-request precheck (NOT persisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_url: Option<String>,
}

/// Manages the request queue.
///
/// See the crate-level docs for the fidelity notes vs the original asyncio
/// queue.
#[derive(Debug)]
pub struct RequestQueue {
    inner: VecDeque<SongRequest>,
    /// Maximum number of items the queue will hold.
    pub max_size: usize,
    /// Request-ID counter. The original increments this from the command
    /// layer (`cmd_random`/`cmd_pump` read `request_queue._request_counter`);
    /// `SongRequestBot` keeps its own separate counter for `!sr` requests.
    request_counter: i64,
    in_progress: bool,
}

impl RequestQueue {
    /// Creates a new queue with the given maximum size.
    pub fn new(max_size: usize) -> Self {
        Self {
            inner: VecDeque::with_capacity(max_size.min(1024)),
            max_size,
            request_counter: 0,
            in_progress: false,
        }
    }

    /// Returns the current request counter and increments it.
    pub fn next_request_id(&mut self) -> i64 {
        let id = self.request_counter;
        self.request_counter += 1;
        id
    }

    /// Adds a request to the queue. Returns `false` if the queue is full
    /// (the request is rejected), `true` otherwise.
    pub fn put(&mut self, request: SongRequest) -> bool {
        if self.inner.len() >= self.max_size {
            // queue full, request rejected
            return false;
        }
        self.inner.push_back(request);
        true
    }

    /// Returns the next request, or `None` if the queue is empty.
    pub fn get(&mut self) -> Option<SongRequest> {
        self.inner.pop_front()
    }

    /// Marks a request as completed. No-op in the synchronous port (see the
    /// crate-level docs).
    pub fn task_done(&mut self) {}

    /// Returns the queue size.
    pub fn qsize(&self) -> usize {
        self.inner.len()
    }

    /// Returns `true` if a request is being processed.
    pub fn is_processing(&self) -> bool {
        self.in_progress
    }

    /// Sets the processing flag.
    pub fn set_processing(&mut self, value: bool) {
        self.in_progress = value;
    }

    /// Returns the next `count` requests without removing them from the queue.
    pub fn get_items(&self, count: usize) -> Vec<&SongRequest> {
        self.inner.iter().take(count).collect()
    }

    /// Returns the next `count` requests (cloned) without removing them.
    pub fn get_items_owned(&self, count: usize) -> Vec<SongRequest> {
        self.inner.iter().take(count).cloned().collect()
    }

    /// Clears the queue.
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    /// Removes the item at the given 0-based `index`. Returns `None` if the
    /// index is out of range.
    pub fn remove_by_index(&mut self, index: usize) -> Option<SongRequest> {
        // VecDeque::remove returns None for an out-of-range index, matching
        // the original.
        self.inner.remove(index)
    }

    /// Returns all items without removing them.
    pub fn get_all_items(&self) -> Vec<&SongRequest> {
        self.inner.iter().collect()
    }

    /// Returns all items (cloned) without removing them.
    pub fn get_all_items_owned(&self) -> Vec<SongRequest> {
        self.inner.iter().cloned().collect()
    }
}

impl Default for RequestQueue {
    fn default() -> Self {
        Self::new(999)
    }
}

/// Cache to avoid duplicate downloads.
///
/// LRU: when full, the oldest entry is evicted. Keys are lowercased queries,
/// matching the original.
#[derive(Debug)]
pub struct DuplicateCache {
    cache: IndexMap<String, (String, String)>,
    max_size: usize,
}

impl DuplicateCache {
    /// Creates a new cache with the given maximum size.
    pub fn new(max_size: usize) -> Self {
        Self {
            cache: IndexMap::new(),
            max_size,
        }
    }

    /// Adds a song to the cache. Evicts the oldest entry when full, matching
    /// the original (which evicts even when updating an existing key while
    /// full).
    pub fn add(&mut self, query: &str, file_path: &str, username: &str) {
        if self.cache.len() >= self.max_size {
            if let Some(old_key) = self.cache.keys().next().cloned() {
                self.cache.swap_remove(&old_key);
            }
        }
        let key = query.to_lowercase();
        // Update in place (preserve position) when the key exists, matching
        // the original dict assignment.
        if let Some(entry) = self.cache.get_mut(&key) {
            *entry = (file_path.to_string(), username.to_string());
        } else {
            self.cache
                .insert(key, (file_path.to_string(), username.to_string()));
        }
    }

    /// Returns the cached `(file_path, username)` for the query, if present.
    pub fn get(&self, query: &str) -> Option<&(String, String)> {
        self.cache.get(&query.to_lowercase())
    }

    /// Removes a song from the cache.
    pub fn remove(&mut self, query: &str) {
        self.cache.swap_remove(&query.to_lowercase());
    }
}

impl Default for DuplicateCache {
    fn default() -> Self {
        Self::new(100)
    }
}

/// The on-disk format for a persisted song. A subset of [`SongRequest`] — only
/// the fields that survive a restart are stored (see the original
/// `SongRequestBot._persist_queue`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedSong {
    pub query: String,
    pub username: String,
    pub channel_id: String,
    pub request_id: i64,
    pub added_at: Option<String>,
    pub resolved_title: Option<String>,
}

impl From<&SongRequest> for PersistedSong {
    fn from(req: &SongRequest) -> Self {
        Self {
            query: req.query.clone(),
            username: req.username.clone(),
            channel_id: req.channel_id.clone(),
            request_id: req.request_id,
            added_at: req.added_at.clone(),
            resolved_title: req.resolved_title.clone(),
        }
    }
}

impl From<&PersistedSong> for SongRequest {
    fn from(song: &PersistedSong) -> Self {
        Self {
            query: song.query.clone(),
            username: song.username.clone(),
            channel_id: song.channel_id.clone(),
            request_id: song.request_id,
            added_at: song.added_at.clone(),
            resolved_title: song.resolved_title.clone(),
            resolved_duration: None,
            resolved_file: None,
            resolved_url: None,
        }
    }
}

/// The full document written by [`QueuePersistence::save`].
#[derive(Serialize)]
struct SaveQueue {
    version: u32,
    last_updated: String,
    songs: Vec<PersistedSong>,
}

/// The subset of the on-disk document that [`QueuePersistence::load`] reads.
/// Only `songs` matters on load; `version`/`last_updated` are ignored, matching
/// the original which does `data.get("songs", [])`.
#[derive(Deserialize)]
struct LoadQueue {
    #[serde(default)]
    songs: Vec<PersistedSong>,
}

/// Persistence layer for the song queue.
///
/// The original is an asyncio layer over generic dicts. This is a synchronous
/// Rust port typed over [`PersistedSong`]. Writes are atomic (temp file +
/// rename), matching the original.
#[derive(Debug)]
pub struct QueuePersistence {
    queue_file: PathBuf,
}

impl QueuePersistence {
    /// Creates a persistence layer writing to `queue_file`, creating the parent
    /// directory if needed.
    pub fn new(queue_file: impl Into<PathBuf>) -> Self {
        let queue_file = queue_file.into();
        if let Some(parent) = queue_file.parent() {
            fs::create_dir_all(parent).ok();
        }
        Self { queue_file }
    }

    /// Creates a persistence layer using the default file `data/queue.json`.
    pub fn with_default_file() -> Self {
        Self::new("data/queue.json")
    }

    /// Returns the path of the queue file.
    pub fn queue_file(&self) -> &Path {
        &self.queue_file
    }

    /// Loads the queue from disk. Returns an empty vec if the file is missing
    /// or cannot be read/parsed (matching the original).
    pub fn load(&self) -> Vec<PersistedSong> {
        if !self.queue_file.exists() {
            return Vec::new();
        }
        let content = match fs::read_to_string(&self.queue_file) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        match serde_json::from_str::<LoadQueue>(&content) {
            Ok(doc) => doc.songs,
            Err(_) => Vec::new(),
        }
    }

    /// Atomically saves the queue to disk. Returns `true` on success.
    pub fn save(&self, songs: &[PersistedSong]) -> bool {
        let temp_file = self.queue_file.with_extension("tmp");
        let doc = SaveQueue {
            version: 1,
            last_updated: now_iso(),
            songs: songs.to_vec(),
        };
        let content = match serde_json::to_string_pretty(&doc) {
            Ok(c) => c,
            Err(_) => return false,
        };
        if fs::write(&temp_file, content).is_err() {
            let _ = fs::remove_file(&temp_file);
            return false;
        }
        if fs::rename(&temp_file, &self.queue_file).is_err() {
            let _ = fs::remove_file(&temp_file);
            return false;
        }
        true
    }

    /// Creates a `.bak` backup of the current file. Returns the backup path,
    /// or `None` if the file doesn't exist or the copy fails.
    pub fn backup(&self) -> Option<PathBuf> {
        if !self.queue_file.exists() {
            return None;
        }
        let backup_path = self.queue_file.with_extension("bak");
        match fs::copy(&self.queue_file, &backup_path) {
            Ok(_) => Some(backup_path),
            Err(_) => None,
        }
    }
}

impl Default for QueuePersistence {
    fn default() -> Self {
        Self::with_default_file()
    }
}

/// Current time as an ISO-8601 string, matching Python's
/// `datetime.now().isoformat()`: local time, microseconds, no timezone suffix.
fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S.%f").to_string()
}

/// Parses an ISO-8601 timestamp as written by `datetime.now().isoformat()`.
/// Python's `isoformat()` omits the `.ffffff` when it is zero, so both forms
/// are tried.
fn parse_ts(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S.%f")
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok())
}

/// A single play-history entry. The `query` field holds the resolved title
/// (matching the original, which stores `resolved_title` under the key
/// `"query"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayEntry {
    pub username: String,
    pub query: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopSong {
    pub title: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopUser {
    pub username: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsToday {
    pub date: String,
    pub total_requests_today: usize,
    pub unique_users_today: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsWeek {
    pub period: String,
    pub total_requests_week: usize,
    pub unique_users_week: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatsMonth {
    pub period: String,
    pub total_requests_month: usize,
    pub unique_users_month: usize,
}

/// The on-disk document written by [`Analytics::save`]. `play_history` is
/// capped to the last 100 entries, matching the original.
#[derive(Serialize)]
struct SaveStats<'a> {
    total_requests: u64,
    total_plays: u64,
    songs_by_user: &'a IndexMap<String, u64>,
    songs_by_title: &'a IndexMap<String, u64>,
    play_history: &'a [PlayEntry],
}

/// The on-disk document read by [`Analytics::load`]. All fields default so
/// that a partial file still loads (matching the original's `.get` defaults).
#[derive(Deserialize)]
struct LoadStats {
    #[serde(default)]
    total_requests: u64,
    #[serde(default)]
    total_plays: u64,
    #[serde(default)]
    songs_by_user: IndexMap<String, u64>,
    #[serde(default)]
    songs_by_title: IndexMap<String, u64>,
    #[serde(default)]
    play_history: Vec<PlayEntry>,
}

/// Manages bot statistics and analytics.
///
/// The original is a synchronous class persisting to `data/stats.json`.
/// This is a faithful Rust port. Note: [`Analytics::record_request`] takes
/// `query` but does not use it (matching the original, where song titles are
/// tracked only in `record_play`).
#[derive(Debug)]
pub struct Analytics {
    stats_file: PathBuf,
    total_requests: u64,
    total_plays: u64,
    songs_by_user: IndexMap<String, u64>,
    songs_by_title: IndexMap<String, u64>,
    play_history: Vec<PlayEntry>,
}

impl Analytics {
    /// Creates an analytics store backed by `data_dir/stats.json`, creating
    /// the directory if needed, and loads existing stats.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        fs::create_dir_all(&data_dir).ok();
        let stats_file = data_dir.join("stats.json");
        let mut self_ = Self {
            stats_file,
            total_requests: 0,
            total_plays: 0,
            songs_by_user: IndexMap::new(),
            songs_by_title: IndexMap::new(),
            play_history: Vec::new(),
        };
        self_.load();
        self_
    }

    /// Loads stats from disk, resetting to defaults if the file is missing or
    /// cannot be parsed (matching the original).
    pub fn load(&mut self) {
        if !self.stats_file.exists() {
            self.reset();
            return;
        }
        match fs::read_to_string(&self.stats_file)
            .ok()
            .and_then(|c| serde_json::from_str::<LoadStats>(&c).ok())
        {
            Some(data) => {
                self.total_requests = data.total_requests;
                self.total_plays = data.total_plays;
                self.songs_by_user = data.songs_by_user;
                self.songs_by_title = data.songs_by_title;
                self.play_history = data.play_history;
            }
            None => self.reset(),
        }
    }

    /// Saves stats to disk. Only the last 100 play-history entries are
    /// persisted (the in-memory list is uncapped), matching the original.
    pub fn save(&self) {
        let start = self.play_history.len().saturating_sub(100);
        let doc = SaveStats {
            total_requests: self.total_requests,
            total_plays: self.total_plays,
            songs_by_user: &self.songs_by_user,
            songs_by_title: &self.songs_by_title,
            play_history: &self.play_history[start..],
        };
        if let Ok(content) = serde_json::to_string_pretty(&doc) {
            let _ = fs::write(&self.stats_file, content);
        }
    }

    /// Resets all statistics to their defaults.
    pub fn reset(&mut self) {
        self.total_requests = 0;
        self.total_plays = 0;
        self.songs_by_user.clear();
        self.songs_by_title.clear();
        self.play_history.clear();
    }

    /// Records a song request. `query` is accepted but not used (matching the
    /// original — titles are tracked in [`Analytics::record_play`]).
    pub fn record_request(&mut self, username: &str, _query: &str) {
        self.total_requests += 1;
        let user_lower = username.to_lowercase();
        let entry = self.songs_by_user.entry(user_lower).or_insert(0);
        *entry += 1;
        self.save();
    }

    /// Records a completed playback, keyed by the resolved title so different
    /// queries for the same song count as one.
    pub fn record_play(&mut self, username: &str, resolved_title: &str) {
        self.total_plays += 1;
        let title_lower = resolved_title.to_lowercase();
        let entry = self.songs_by_title.entry(title_lower).or_insert(0);
        *entry += 1;
        self.play_history.push(PlayEntry {
            username: username.to_string(),
            query: resolved_title.to_string(),
            timestamp: now_iso(),
        });
        self.save();
    }

    pub fn get_total_requests(&self) -> u64 {
        self.total_requests
    }

    pub fn get_total_plays(&self) -> u64 {
        self.total_plays
    }

    /// Returns the `n` most played songs, by count descending.
    pub fn get_top_songs(&self, n: usize) -> Vec<TopSong> {
        let mut items: Vec<TopSong> = self
            .songs_by_title
            .iter()
            .map(|(title, count)| TopSong {
                title: title.clone(),
                count: *count,
            })
            .collect();
        // sort_by_key is stable: ties keep insertion order, matching Python's sorted.
        items.sort_by_key(|x| Reverse(x.count));
        items.truncate(n);
        items
    }

    /// Returns the `n` users with the most requests, by count descending.
    pub fn get_top_users(&self, n: usize) -> Vec<TopUser> {
        let mut items: Vec<TopUser> = self
            .songs_by_user
            .iter()
            .map(|(username, count)| TopUser {
                username: username.clone(),
                count: *count,
            })
            .collect();
        items.sort_by_key(|x| Reverse(x.count));
        items.truncate(n);
        items
    }

    /// Returns today's statistics.
    pub fn get_stats_today(&self) -> StatsToday {
        let today = Local::now().naive_local().date();
        let today_plays: Vec<&PlayEntry> = self
            .play_history
            .iter()
            .filter(|p| {
                parse_ts(&p.timestamp)
                    .map(|dt| dt.date() == today)
                    .unwrap_or(false)
            })
            .collect();
        let unique = today_plays
            .iter()
            .map(|p| &p.username)
            .collect::<std::collections::HashSet<_>>();
        StatsToday {
            date: today.to_string(),
            total_requests_today: today_plays.len(),
            unique_users_today: unique.len(),
        }
    }

    /// Returns the statistics for the last 7 days.
    pub fn get_stats_week(&self) -> StatsWeek {
        let week_ago = Local::now().naive_local() - Duration::days(7);
        let week_plays: Vec<&PlayEntry> = self
            .play_history
            .iter()
            .filter(|p| {
                parse_ts(&p.timestamp)
                    .map(|dt| dt >= week_ago)
                    .unwrap_or(false)
            })
            .collect();
        let unique = week_plays
            .iter()
            .map(|p| &p.username)
            .collect::<std::collections::HashSet<_>>();
        StatsWeek {
            period: "last_7_days".to_string(),
            total_requests_week: week_plays.len(),
            unique_users_week: unique.len(),
        }
    }

    /// Returns the statistics for the last 30 days.
    pub fn get_stats_month(&self) -> StatsMonth {
        let month_ago = Local::now().naive_local() - Duration::days(30);
        let month_plays: Vec<&PlayEntry> = self
            .play_history
            .iter()
            .filter(|p| {
                parse_ts(&p.timestamp)
                    .map(|dt| dt >= month_ago)
                    .unwrap_or(false)
            })
            .collect();
        let unique = month_plays
            .iter()
            .map(|p| &p.username)
            .collect::<std::collections::HashSet<_>>();
        StatsMonth {
            period: "last_30_days".to_string(),
            total_requests_month: month_plays.len(),
            unique_users_month: unique.len(),
        }
    }

    /// Returns the last `n` play-history entries.
    pub fn get_play_history(&self, n: usize) -> Vec<PlayEntry> {
        let start = self.play_history.len().saturating_sub(n);
        self.play_history[start..].to_vec()
    }
}

// ============================================================================
// PlaylistManager — user playlists
// ============================================================================

/// Cooldown between `pompa_songs` calls, in minutes. The original reads this
/// from config (`playlist.pompa_cooldown_minutes`, default 15).
const PUMP_COOLDOWN_MINUTES: i64 = 15;

/// Represents a song in a playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistSong {
    pub query: String,
    pub file_path: String,
    pub username_original: String,
    pub added_at: String,
}

/// Represents a user playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub songs: Vec<PlaylistSong>,
    pub created_at: String,
    pub last_modified: String,
    pub recently_pumped_queries: Vec<String>,
    pub last_pumped_at: Option<String>,
}

/// Matches whether `word` appears as a whole word in `query_lower`, replicating
/// Python's `re.search(r"\b{word}\b", query_lower)` (Unicode word boundaries).
/// Used by `remove_song_from_playlist` to avoid false positives (e.g. "ft"
/// would not match "After Tonight").
fn word_boundary_match(word: &str, query_lower: &str) -> bool {
    // INFALLIBLE: regex::escape guarantees the word is a valid literal and
    // \b...\b is always a valid pattern.
    let re = regex::Regex::new(&format!(r"\b{}\b", regex::escape(word))).expect("valid regex");
    re.is_match(query_lower)
}

/// Manages all user playlists.
///
/// The original is a synchronous class persisting one JSON file per user at
/// `data_dir/<username>.json`, each holding `{playlist_id: playlist}`.
/// This is a faithful Rust port. Playlists are lazily loaded on first access
/// and saved after every mutation, like the original.
#[derive(Debug)]
pub struct PlaylistManager {
    data_dir: PathBuf,
    playlists: IndexMap<String, IndexMap<String, Playlist>>,
}

impl PlaylistManager {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        fs::create_dir_all(&data_dir).ok();
        Self {
            data_dir,
            playlists: IndexMap::new(),
        }
    }

    fn get_user_file(&self, username: &str) -> PathBuf {
        self.data_dir.join(format!("{}.json", username))
    }

    fn load_user_playlists(&self, username: &str) -> IndexMap<String, Playlist> {
        let content = match fs::read_to_string(self.get_user_file(username)) {
            Ok(c) => c,
            Err(_) => return IndexMap::new(),
        };
        match serde_json::from_str::<IndexMap<String, Playlist>>(&content) {
            Ok(d) => d,
            Err(_) => IndexMap::new(),
        }
    }

    fn save_user_playlists(&self, username: &str) {
        let user_file = self.get_user_file(username);
        let Some(map) = self.playlists.get(username) else {
            return;
        };
        if let Ok(content) = serde_json::to_string_pretty(map) {
            let _ = fs::write(&user_file, content);
        }
    }

    /// Updates a song's file path in a playlist and saves.
    pub fn update_song_file_path(
        &mut self,
        username: &str,
        playlist_name: &str,
        query: &str,
        file_path: &str,
    ) {
        if let Some(playlist) = self.find_playlist_mut(username, playlist_name) {
            for s in &mut playlist.songs {
                if s.query == query {
                    s.file_path = file_path.to_string();
                }
            }
            self.save_user_playlists(username);
        }
    }

    /// Loads a user's playlists from disk if not already loaded, and returns a
    /// mutable reference to their map.
    fn ensure_loaded(&mut self, username: &str) -> &mut IndexMap<String, Playlist> {
        if !self.playlists.contains_key(username) {
            let loaded = self.load_user_playlists(username);
            self.playlists.insert(username.to_string(), loaded);
        }
        // INFALLIBLE: the key was inserted above if it was missing.
        self.playlists
            .get_mut(username)
            .expect("key present after ensure")
    }

    fn find_playlist_mut(&mut self, username: &str, playlist_name: &str) -> Option<&mut Playlist> {
        let map = self.ensure_loaded(username);
        map.values_mut()
            .find(|p| p.name.to_lowercase() == playlist_name.to_lowercase())
    }

    pub fn create_playlist(&mut self, username: &str, name: &str) -> Option<Playlist> {
        let exists = self
            .ensure_loaded(username)
            .values()
            .any(|p| p.name.to_lowercase() == name.to_lowercase());
        if exists {
            return None;
        }
        let playlist_id = Uuid::new_v4().as_u128().to_string();
        let now = now_iso();
        let playlist = Playlist {
            id: playlist_id.clone(),
            name: name.to_string(),
            songs: Vec::new(),
            created_at: now.clone(),
            last_modified: now,
            recently_pumped_queries: Vec::new(),
            last_pumped_at: None,
        };
        {
            let map = self.ensure_loaded(username);
            map.insert(playlist_id, playlist.clone());
        }
        self.save_user_playlists(username);
        Some(playlist)
    }

    pub fn get_user_playlists(&mut self, username: &str) -> Vec<Playlist> {
        self.ensure_loaded(username).values().cloned().collect()
    }

    pub fn get_playlist(&mut self, username: &str, playlist_id: &str) -> Option<&Playlist> {
        let map = self.ensure_loaded(username);
        map.get(playlist_id)
    }

    pub fn get_playlist_by_name(&mut self, username: &str, name: &str) -> Option<&Playlist> {
        let map = self.ensure_loaded(username);
        map.values()
            .find(|p| p.name.to_lowercase() == name.to_lowercase())
    }

    pub fn add_song_to_playlist(
        &mut self,
        username: &str,
        playlist_name: &str,
        query: &str,
        file_path: &str,
        original_user: &str,
    ) -> bool {
        let added = self
            .find_playlist_mut(username, playlist_name)
            .map(|p| {
                p.songs.push(PlaylistSong {
                    query: query.to_string(),
                    file_path: file_path.to_string(),
                    username_original: original_user.to_string(),
                    added_at: now_iso(),
                });
                p.last_modified = now_iso();
            })
            .is_some();
        if added {
            self.save_user_playlists(username);
        }
        added
    }

    pub fn remove_song_from_playlist(
        &mut self,
        username: &str,
        playlist_name: &str,
        index_or_name: &str,
    ) -> bool {
        let removed = self
            .find_playlist_mut(username, playlist_name)
            .map(|p| {
                // Try to interpret as a number (1-based).
                if let Ok(num) = index_or_name.parse::<i64>() {
                    let index = num - 1;
                    if index >= 0 && (index as usize) < p.songs.len() {
                        p.songs.remove(index as usize);
                        p.last_modified = now_iso();
                        return true;
                    }
                    return false;
                }
                // Search by name/title using word-boundary matching.
                let search_lower = index_or_name.to_lowercase();
                let words: Vec<&str> = search_lower.split_whitespace().collect();
                for i in 0..p.songs.len() {
                    let query_lower = p.songs[i].query.to_lowercase();
                    if words.iter().all(|w| word_boundary_match(w, &query_lower)) {
                        p.songs.remove(i);
                        p.last_modified = now_iso();
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
        if removed {
            self.save_user_playlists(username);
        }
        removed
    }

    pub fn swap_songs_in_playlist(
        &mut self,
        username: &str,
        playlist_name: &str,
        index1: &str,
        index2: &str,
    ) -> bool {
        let swapped = self
            .find_playlist_mut(username, playlist_name)
            .map(|p| {
                let Ok(num1) = index1.parse::<i64>() else {
                    return false;
                };
                let Ok(num2) = index2.parse::<i64>() else {
                    return false;
                };
                let idx1 = num1 - 1;
                let idx2 = num2 - 1;
                if idx1 >= 0
                    && idx2 >= 0
                    && (idx1 as usize) < p.songs.len()
                    && (idx2 as usize) < p.songs.len()
                {
                    p.songs.swap(idx1 as usize, idx2 as usize);
                    p.last_modified = now_iso();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if swapped {
            self.save_user_playlists(username);
        }
        swapped
    }

    /// Deletes a playlist entirely (by ID). Returns `true` if it existed.
    /// The Python original had no equivalent method and mutated the internal
    /// map directly.
    pub fn delete_playlist(&mut self, username: &str, playlist_id: &str) -> bool {
        let map = self.ensure_loaded(username);
        if map.swap_remove(playlist_id).is_some() {
            self.save_user_playlists(username);
            true
        } else {
            false
        }
    }

    pub fn clear_playlist(&mut self, username: &str, playlist_name: &str) -> bool {
        let cleared = self
            .find_playlist_mut(username, playlist_name)
            .map(|p| {
                p.songs.clear();
                p.last_modified = now_iso();
            })
            .is_some();
        if cleared {
            self.save_user_playlists(username);
        }
        cleared
    }

    pub fn get_playlist_songs(&mut self, username: &str, playlist_name: &str) -> Vec<PlaylistSong> {
        let map = self.ensure_loaded(username);
        let Some(playlist) = map
            .values()
            .find(|p| p.name.to_lowercase() == playlist_name.to_lowercase())
        else {
            return Vec::new();
        };
        playlist.songs.clone()
    }

    pub fn pompa_songs(
        &mut self,
        username: &str,
        playlist_name: &str,
        n: usize,
    ) -> (Vec<PlaylistSong>, String, Vec<String>) {
        let result = self.find_playlist_mut(username, playlist_name).map(|p| {
            if p.songs.is_empty() {
                return (Vec::new(), String::new(), Vec::new());
            }
            // Check cooldown.
            if let Some(last_pumped) = &p.last_pumped_at {
                if let Some(last_dt) = parse_ts(last_pumped) {
                    let now = Local::now().naive_local();
                    let elapsed_min = (now - last_dt).num_seconds() as f64 / 60.0;
                    if elapsed_min < PUMP_COOLDOWN_MINUTES as f64 {
                        let remaining = (PUMP_COOLDOWN_MINUTES as f64 - elapsed_min) as i64;
                        return (
                            Vec::new(),
                            format!("⏳ Cooldown active. Try again in {} minutes.", remaining),
                            Vec::new(),
                        );
                    }
                }
            }
            // Filter songs not recently pumped.
            let excluded: std::collections::HashSet<&str> = p
                .recently_pumped_queries
                .iter()
                .map(|s| s.as_str())
                .collect();
            let available: Vec<PlaylistSong> = p
                .songs
                .iter()
                .filter(|s| !excluded.contains(s.query.as_str()))
                .cloned()
                .collect();
            let available: Vec<PlaylistSong> = if available.is_empty() {
                // None available: reset tracking and use all songs.
                p.recently_pumped_queries.clear();
                p.songs.clone()
            } else {
                available
            };
            // Take up to N random songs.
            let count = n.min(available.len());
            let mut rng = rand::thread_rng();
            let chosen: Vec<PlaylistSong> = available
                .choose_multiple(&mut rng, count)
                .cloned()
                .collect();
            // Update tracking.
            p.recently_pumped_queries = chosen.iter().map(|s| s.query.clone()).collect();
            p.last_pumped_at = Some(now_iso());
            p.last_modified = now_iso();
            (chosen, String::new(), Vec::new())
        });
        if result.is_some() {
            self.save_user_playlists(username);
        }
        result.unwrap_or((Vec::new(), String::new(), Vec::new()))
    }
}

// ============================================================================
// AnalyticsCommands — formatting wrapper for the !stats family
// ============================================================================

/// Handles all statistics commands. A thin formatting wrapper over
/// [`Analytics`]. The original methods are async and take a `username` (used
/// only for logging); the Rust port is synchronous and ignores `username`.
///
/// The analytics store is shared with the bot (which records requests/plays)
/// via `Arc<Mutex<Analytics>>`, mirroring the single shared instance in the
/// original.
#[derive(Debug)]
pub struct AnalyticsCommands {
    analytics: std::sync::Arc<std::sync::Mutex<Analytics>>,
}

impl AnalyticsCommands {
    pub fn new(analytics: std::sync::Arc<std::sync::Mutex<Analytics>>) -> Self {
        Self { analytics }
    }

    /// `!stats` — general statistics.
    pub fn cmd_stats(&self, _username: &str) -> String {
        let a = self.analytics.lock().unwrap();
        let total_requests = a.get_total_requests();
        let total_plays = a.get_total_plays();
        let today = a.get_stats_today();
        let week = a.get_stats_week();
        [
            "📊 Bot Statistics:",
            &format!("  • Total requests: {}", total_requests),
            &format!("  • Total plays: {}", total_plays),
            &format!("  • Today: {} requests", today.total_requests_today),
            &format!("  • This week: {} requests", week.total_requests_week),
        ]
        .join("\n")
    }

    /// `!top_songs [n]` — the N most requested songs (max 5).
    pub fn cmd_top_songs(&self, _username: &str, n: usize) -> String {
        let n = n.min(5);
        let songs = self.analytics.lock().unwrap().get_top_songs(n);
        if songs.is_empty() {
            return "📭 No statistics available.".to_string();
        }
        let mut lines = vec![format!("🎵 Top {} Requested Songs:", songs.len())];
        for (i, song) in (1..).zip(songs.iter()) {
            lines.push(format!("  {}. {} - {} times", i, song.title, song.count));
        }
        lines.join("\n")
    }

    /// `!top_users [n]` — the users with the most requests.
    pub fn cmd_top_users(&self, _username: &str, n: usize) -> String {
        let users = self.analytics.lock().unwrap().get_top_users(n);
        if users.is_empty() {
            return "📭 No statistics available.".to_string();
        }
        let mut lines = vec![format!("👥 Top {} Users:", n)];
        for (i, user) in (1..).zip(users.iter()) {
            lines.push(format!(
                "  {}. @{} - {} requests",
                i, user.username, user.count
            ));
        }
        lines.join("\n")
    }

    /// `!history [n]` — last N songs played (hard 500-char limit).
    pub fn cmd_history(&self, _username: &str, n: usize) -> String {
        let history = self.analytics.lock().unwrap().get_play_history(n);
        if history.is_empty() {
            return "📭 No songs played yet. Use !sr <song> to start!".to_string();
        }
        let mut song_lines: Vec<String> = Vec::new();
        for (i, entry) in (1..).zip(history.iter().rev()) {
            let time_str = if let Some(dt) = parse_ts(&entry.timestamp) {
                dt.format("%d/%m %H:%M").to_string()
            } else {
                entry.timestamp.clone()
            };
            let line = format!(
                "  {}. **{}** (@{}) — {}",
                i, entry.query, entry.username, time_str
            );
            let header = format!("🎧 Last {} songs played:", song_lines.len() + 1);
            let candidate = {
                let mut parts = vec![header];
                parts.extend(song_lines.iter().cloned());
                parts.push(line.clone());
                parts.join("\n")
            };
            if candidate.chars().count() > 500 {
                break;
            }
            song_lines.push(line);
        }
        let mut out = vec![format!("🎧 Last {} songs played:", song_lines.len())];
        out.extend(song_lines.iter().cloned());
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: i64, query: &str) -> SongRequest {
        SongRequest {
            query: query.to_string(),
            username: "user".to_string(),
            channel_id: "chan".to_string(),
            request_id: id,
            added_at: None,
            resolved_title: None,
            resolved_duration: None,
            resolved_file: None,
            resolved_url: None,
        }
    }

    // ---- DuplicateCache ----

    #[test]
    fn duplicate_add_get_roundtrip() {
        let mut c = DuplicateCache::new(100);
        c.add("song", "file.mp3", "user");
        assert_eq!(
            c.get("song"),
            Some(&("file.mp3".to_string(), "user".to_string()))
        );
    }

    #[test]
    fn duplicate_case_insensitive() {
        let mut c = DuplicateCache::new(100);
        c.add("Song Name", "f.mp3", "u");
        assert!(c.get("SONG NAME").is_some());
        assert!(c.get("song name").is_some());
    }

    #[test]
    fn duplicate_lru_eviction() {
        let mut c = DuplicateCache::new(2);
        c.add("a", "fa", "ua");
        c.add("b", "fb", "ub");
        // adding a third evicts the oldest ("a")
        c.add("c", "fc", "uc");
        assert!(c.get("a").is_none());
        assert!(c.get("b").is_some());
        assert!(c.get("c").is_some());
    }

    #[test]
    fn duplicate_remove() {
        let mut c = DuplicateCache::new(100);
        c.add("song", "f.mp3", "u");
        c.remove("song");
        assert!(c.get("song").is_none());
    }

    #[test]
    fn duplicate_update_preserves_position() {
        // Original dict assignment updates in place; the updated key must NOT
        // move to the most-recent position.
        let mut c = DuplicateCache::new(3);
        c.add("a", "fa1", "ua");
        c.add("b", "fb", "ub");
        // re-add "a" with a new value: "a" stays at the front (oldest).
        c.add("a", "fa2", "ua2");
        assert_eq!(c.get("a"), Some(&("fa2".to_string(), "ua2".to_string())));
        // now add two more; the eviction order must drop "a" (still oldest)
        // before "b".
        c.add("c", "fc", "uc");
        c.add("d", "fd", "ud");
        assert!(c.get("a").is_none());
        assert!(c.get("b").is_some());
    }

    // ---- RequestQueue ----

    #[test]
    fn queue_put_get_roundtrip() {
        let mut q = RequestQueue::new(10);
        q.put(req(1, "a"));
        q.put(req(2, "b"));
        assert_eq!(q.qsize(), 2);
        let first = q.get().unwrap();
        assert_eq!(first.query, "a");
        let second = q.get().unwrap();
        assert_eq!(second.query, "b");
        assert!(q.get().is_none());
    }

    #[test]
    fn queue_full_rejects() {
        let mut q = RequestQueue::new(1);
        assert!(q.put(req(1, "a")));
        assert!(!q.put(req(2, "b"))); // queue full
        assert_eq!(q.qsize(), 1);
    }

    #[test]
    fn queue_get_items() {
        let mut q = RequestQueue::new(10);
        for i in 0..5 {
            q.put(req(i, "x"));
        }
        assert_eq!(q.get_items(3).len(), 3);
        // items are not removed
        assert_eq!(q.qsize(), 5);
    }

    #[test]
    fn queue_remove_by_index() {
        let mut q = RequestQueue::new(10);
        q.put(req(0, "a"));
        q.put(req(1, "b"));
        q.put(req(2, "c"));
        let removed = q.remove_by_index(1).unwrap();
        assert_eq!(removed.query, "b");
        assert_eq!(q.qsize(), 2);
        assert!(q.remove_by_index(99).is_none()); // out of range
    }

    #[test]
    fn queue_clear() {
        let mut q = RequestQueue::new(10);
        q.put(req(0, "a"));
        q.put(req(1, "b"));
        q.clear();
        assert_eq!(q.qsize(), 0);
    }

    // ---- SongRequest serde ----

    #[test]
    fn song_request_serde_roundtrip() {
        let r = req(7, "hello");
        let s = serde_json::to_string(&r).unwrap();
        let back: SongRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn song_request_deserializes_partial() {
        // The original dataclass defaults the resolved_* fields to None.
        let s = r#"{"query":"q","username":"u","channel_id":"c","request_id":1}"#;
        let r: SongRequest = serde_json::from_str(s).unwrap();
        assert_eq!(r.request_id, 1);
        assert!(r.added_at.is_none());
        assert!(r.resolved_title.is_none());
    }

    // ---- QueuePersistence ----

    fn fresh_dir(name: &str) -> PathBuf {
        let mut d = std::env::temp_dir();
        d.push(format!("melos-core-test-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn song(q: &str, id: i64) -> PersistedSong {
        PersistedSong {
            query: q.to_string(),
            username: "u".to_string(),
            channel_id: "c".to_string(),
            request_id: id,
            added_at: Some("2026-01-01T00:00:00.000000".to_string()),
            resolved_title: None,
        }
    }

    #[test]
    fn persist_save_load_roundtrip() {
        let dir = fresh_dir("roundtrip");
        let file = dir.join("queue.json");
        let p = QueuePersistence::new(&file);
        let songs = vec![song("a", 1), song("b", 2)];
        assert!(p.save(&songs));
        let loaded = p.load();
        assert_eq!(loaded, songs);
    }

    #[test]
    fn persist_load_missing() {
        let dir = fresh_dir("missing");
        let file = dir.join("queue.json");
        let p = QueuePersistence::new(&file);
        assert!(p.load().is_empty());
    }

    #[test]
    fn persist_save_no_tmp_leftover() {
        let dir = fresh_dir("notmp");
        let file = dir.join("queue.json");
        let tmp = file.with_extension("tmp");
        let p = QueuePersistence::new(&file);
        assert!(p.save(&[song("a", 1)]));
        assert!(file.exists());
        assert!(!tmp.exists());
    }

    #[test]
    fn persist_save_writes_version_and_songs() {
        let dir = fresh_dir("version");
        let file = dir.join("queue.json");
        let p = QueuePersistence::new(&file);
        assert!(p.save(&[song("a", 1)]));
        let raw = fs::read_to_string(&file).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["version"], 1);
        assert!(v["last_updated"].is_string());
        assert_eq!(v["songs"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn persist_backup() {
        let dir = fresh_dir("backup");
        let file = dir.join("queue.json");
        let p = QueuePersistence::new(&file);
        // no file yet -> no backup
        assert!(p.backup().is_none());
        assert!(p.save(&[song("a", 1)]));
        let bak = p.backup().unwrap();
        assert!(bak.exists());
        assert_eq!(bak.file_name().unwrap(), "queue.bak");
    }

    #[test]
    fn persist_load_ignores_version_and_last_updated() {
        // The original only reads "songs"; a file without version/last_updated
        // must still load.
        let dir = fresh_dir("loadmin");
        let file = dir.join("queue.json");
        fs::write(&file, r#"{"songs":[{"query":"a","username":"u","channel_id":"c","request_id":1,"added_at":null,"resolved_title":null}]}"#).unwrap();
        let p = QueuePersistence::new(&file);
        assert_eq!(p.load().len(), 1);
        assert_eq!(p.load()[0].query, "a");
    }

    // ---- PersistedSong <-> SongRequest ----

    #[test]
    fn persist_conversion_roundtrip() {
        let mut r = req(5, "hello");
        r.added_at = Some("2026-01-02T03:04:05.000000".to_string());
        r.resolved_title = Some("Title".to_string());
        r.resolved_duration = Some(120);
        r.resolved_file = Some("/tmp/f.mp3".to_string());
        r.resolved_url = Some("http://x".to_string());
        let p = PersistedSong::from(&r);
        // only the 6 persisted fields survive
        assert_eq!(p.query, "hello");
        assert_eq!(p.request_id, 5);
        assert_eq!(p.added_at, r.added_at);
        assert_eq!(p.resolved_title, r.resolved_title);
        let back = SongRequest::from(&p);
        assert_eq!(back.query, r.query);
        assert_eq!(back.request_id, r.request_id);
        assert_eq!(back.added_at, r.added_at);
        assert_eq!(back.resolved_title, r.resolved_title);
        // the 3 non-persisted fields are reset to None on restore
        assert!(back.resolved_duration.is_none());
        assert!(back.resolved_file.is_none());
        assert!(back.resolved_url.is_none());
    }

    // ---- Analytics ----

    fn analytics(name: &str) -> Analytics {
        Analytics::new(fresh_dir(name).join("data"))
    }

    #[test]
    fn analytics_record_request_counts_user() {
        let mut a = analytics("req");
        a.record_request("Alice", "song1");
        a.record_request("alice", "song2"); // case-insensitive user
        a.record_request("Bob", "song3");
        assert_eq!(a.get_total_requests(), 3);
        let top = a.get_top_users(10);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].username, "alice");
        assert_eq!(top[0].count, 2);
        assert_eq!(top[1].username, "bob");
        assert_eq!(top[1].count, 1);
    }

    #[test]
    fn analytics_record_play_counts_title_and_history() {
        let mut a = analytics("play");
        a.record_play("Alice", "Bella Ciao");
        a.record_play("Bob", "bella ciao"); // same title, different case
        assert_eq!(a.get_total_plays(), 2);
        let top = a.get_top_songs(10);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].title, "bella ciao");
        assert_eq!(top[0].count, 2);
        let hist = a.get_play_history(20);
        assert_eq!(hist.len(), 2);
        // the history entry's "query" field holds the resolved title
        assert_eq!(hist[0].query, "Bella Ciao");
        assert_eq!(hist[0].username, "Alice");
    }

    #[test]
    fn analytics_top_songs_sorted_desc() {
        let mut a = analytics("top");
        a.record_play("u", "a");
        a.record_play("u", "b");
        a.record_play("u", "b");
        a.record_play("u", "c");
        a.record_play("u", "c");
        a.record_play("u", "c");
        let top = a.get_top_songs(2);
        assert_eq!(top[0].title, "c");
        assert_eq!(top[0].count, 3);
        assert_eq!(top[1].title, "b");
        assert_eq!(top[1].count, 2);
    }

    #[test]
    fn analytics_stats_today() {
        let mut a = analytics("today");
        // two plays today by two users
        a.record_play("Alice", "x");
        a.record_play("Bob", "y");
        let today = a.get_stats_today();
        assert_eq!(today.total_requests_today, 2);
        assert_eq!(today.unique_users_today, 2);
        // date is today's ISO date
        let expected = chrono::Local::now().naive_local().date().to_string();
        assert_eq!(today.date, expected);
    }

    #[test]
    fn analytics_play_history_cap_on_save() {
        let dir = fresh_dir("cap").join("data");
        let mut a = Analytics::new(&dir);
        // record 150 plays; in-memory keeps all, save persists only last 100
        for i in 0..150 {
            a.record_play("u", &format!("s{}", i));
        }
        assert_eq!(a.get_play_history(200).len(), 150); // in-memory uncapped
                                                        // reload from disk: only 100 persisted
        let reloaded = Analytics::new(&dir);
        assert_eq!(reloaded.get_play_history(200).len(), 100);
    }

    #[test]
    fn analytics_persist_roundtrip() {
        let dir = fresh_dir("persist").join("data");
        let mut a = Analytics::new(&dir);
        a.record_request("Alice", "q");
        a.record_play("Alice", "Bella Ciao");
        let total_req = a.get_total_requests();
        let total_pl = a.get_total_plays();
        // reload
        let b = Analytics::new(&dir);
        assert_eq!(b.get_total_requests(), total_req);
        assert_eq!(b.get_total_plays(), total_pl);
        assert_eq!(b.get_top_users(10)[0].username, "alice");
        assert_eq!(b.get_top_songs(10)[0].title, "bella ciao");
    }

    #[test]
    fn analytics_reset_on_corrupt_file() {
        let dir = fresh_dir("corrupt").join("data");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stats.json"), "not json{{").unwrap();
        let a = Analytics::new(&dir);
        assert_eq!(a.get_total_requests(), 0);
        assert!(a.get_top_users(10).is_empty());
    }

    // ---- PlaylistManager ----

    #[test]
    fn playlist_create_and_duplicate() {
        let dir = fresh_dir("pl-create");
        let mut m = PlaylistManager::new(&dir);
        let p = m.create_playlist("alice", "Favorites").unwrap();
        assert_eq!(p.name, "Favorites");
        // case-insensitive duplicate name -> None
        assert!(m.create_playlist("alice", "favorites").is_none());
        assert_eq!(m.get_user_playlists("alice").len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_add_and_get_songs() {
        let dir = fresh_dir("pl-add");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        assert!(m.add_song_to_playlist("alice", "F", "Song A", "/a.mp3", "bob"));
        assert!(m.add_song_to_playlist("alice", "F", "Song B", "/b.mp3", "carol"));
        let songs = m.get_playlist_songs("alice", "F");
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].query, "Song A");
        assert!(!m.add_song_to_playlist("alice", "Missing", "X", "/x", "y"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_remove_by_index() {
        let dir = fresh_dir("pl-rm-idx");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        m.add_song_to_playlist("alice", "F", "A", "/a", "u");
        m.add_song_to_playlist("alice", "F", "B", "/b", "u");
        m.add_song_to_playlist("alice", "F", "C", "/c", "u");
        // 1-based index 2 -> removes B
        assert!(m.remove_song_from_playlist("alice", "F", "2"));
        let songs = m.get_playlist_songs("alice", "F");
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].query, "A");
        assert_eq!(songs[1].query, "C");
        assert!(!m.remove_song_from_playlist("alice", "F", "99")); // out of range
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_remove_by_name_word_boundary() {
        let dir = fresh_dir("pl-rm-name");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        m.add_song_to_playlist("alice", "F", "After Tonight", "/a", "u");
        m.add_song_to_playlist("alice", "F", "Tonight Ft. X", "/t", "u");
        // "tonight" matches both; remove the first occurrence (After Tonight).
        assert!(m.remove_song_from_playlist("alice", "F", "tonight"));
        let songs = m.get_playlist_songs("alice", "F");
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].query, "Tonight Ft. X");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_swap() {
        let dir = fresh_dir("pl-swap");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        m.add_song_to_playlist("alice", "F", "A", "/a", "u");
        m.add_song_to_playlist("alice", "F", "B", "/b", "u");
        m.add_song_to_playlist("alice", "F", "C", "/c", "u");
        assert!(m.swap_songs_in_playlist("alice", "F", "1", "3"));
        let songs = m.get_playlist_songs("alice", "F");
        assert_eq!(songs[0].query, "C");
        assert_eq!(songs[1].query, "B");
        assert_eq!(songs[2].query, "A");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_clear() {
        let dir = fresh_dir("pl-clear");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        m.add_song_to_playlist("alice", "F", "A", "/a", "u");
        assert!(m.clear_playlist("alice", "F"));
        assert!(m.get_playlist_songs("alice", "F").is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_persist_and_reload() {
        let dir = fresh_dir("pl-persist");
        {
            let mut m = PlaylistManager::new(&dir);
            m.create_playlist("alice", "F").unwrap();
            m.add_song_to_playlist("alice", "F", "Song A", "/a", "u");
            m.add_song_to_playlist("alice", "F", "Song B", "/b", "u");
        }
        // Reload from disk with a new manager.
        let mut m2 = PlaylistManager::new(&dir);
        let songs = m2.get_playlist_songs("alice", "F");
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].query, "Song A");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_pompa_selects_n() {
        let dir = fresh_dir("pl-pompa");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        for q in ["A", "B", "C", "D", "E"] {
            m.add_song_to_playlist("alice", "F", q, &format!("/{}/", q), "u");
        }
        let (selected, msg, _) = m.pompa_songs("alice", "F", 3);
        assert_eq!(selected.len(), 3);
        assert!(msg.is_empty());
        let pl = m.get_playlist_by_name("alice", "F").unwrap();
        assert_eq!(pl.recently_pumped_queries.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_pompa_cooldown() {
        let dir = fresh_dir("pl-pompa-cd");
        let mut m = PlaylistManager::new(&dir);
        m.create_playlist("alice", "F").unwrap();
        m.add_song_to_playlist("alice", "F", "A", "/a", "u");
        m.add_song_to_playlist("alice", "F", "B", "/b", "u");
        m.add_song_to_playlist("alice", "F", "C", "/c", "u");
        // First pump works.
        let (s1, _, _) = m.pompa_songs("alice", "F", 3);
        assert_eq!(s1.len(), 3);
        // Second pump immediately after -> cooldown.
        let (s2, msg, _) = m.pompa_songs("alice", "F", 3);
        assert!(s2.is_empty());
        assert!(msg.starts_with("⏳ Cooldown"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_boundary_helper() {
        assert!(word_boundary_match("tonight", "tonight ft. x"));
        assert!(word_boundary_match("tonight", "after tonight"));
        assert!(!word_boundary_match("ft", "after tonight"));
        assert!(word_boundary_match("ft", "tonight ft. x"));
    }

    // ---- AnalyticsCommands ----

    fn analytics_with_data(name: &str) -> Analytics {
        let dir = fresh_dir(name);
        let mut a = Analytics::new(&dir);
        a.record_request("alice", "Song A");
        a.record_request("bob", "Song A");
        a.record_play("alice", "Song A (Title)");
        a.record_play("bob", "Song A (Title)");
        let _ = fs::remove_dir_all(&dir);
        a
    }

    #[test]
    fn analytics_cmds_stats() {
        let cmds = AnalyticsCommands::new(std::sync::Arc::new(std::sync::Mutex::new(
            analytics_with_data("ac-stats"),
        )));
        let out = cmds.cmd_stats("u");
        assert!(out.starts_with("📊 Bot Statistics:"));
        assert!(out.contains("Total requests: 2"));
        assert!(out.contains("Total plays: 2"));
    }

    #[test]
    fn analytics_cmds_top_songs() {
        let cmds = AnalyticsCommands::new(std::sync::Arc::new(std::sync::Mutex::new(
            analytics_with_data("ac-top"),
        )));
        let out = cmds.cmd_top_songs("u", 5);
        assert!(out.starts_with("🎵 Top 1 Requested Songs:"));
        assert!(out.contains("1. song a (title) - 2 times"));
    }

    #[test]
    fn analytics_cmds_history() {
        let cmds = AnalyticsCommands::new(std::sync::Arc::new(std::sync::Mutex::new(
            analytics_with_data("ac-history"),
        )));
        let out = cmds.cmd_history("u", 5);
        assert!(out.starts_with("🎧 Last 2 songs played:"));
        // newest first: bob (2nd play) then alice (1st play)
        assert!(out.contains("**Song A (Title)** (@bob)"));
        assert!(out.contains("**Song A (Title)** (@alice)"));
        let _ = out;
    }
}
