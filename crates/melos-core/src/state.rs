//! Shared mutable bot state, mirroring the fields of `SongRequestBot` that the
//! command layer reads/writes (`repeat_mode`, `repeat_count`,
//! `repeat_remaining`, `last_random_song`, `_vote_skip_voters`, `_vote_active`,
//! `_request_counter`, `_start_time`).
//!
//! In Python these live directly on the bot instance and the command objects
//! reach them through a `bot` reference. Here they are grouped in a struct
//! shared via `Arc<Mutex<BotState>>` so both the bot and the command layer can
//! mutate them.

use std::collections::HashSet;
use std::time::Instant;

/// Repeat mode: `'off'`, `'count'` or `'infinite'` in the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    Count,
    Infinite,
}

/// The mutable state shared between the bot and the command layer.
#[derive(Debug)]
pub struct BotState {
    /// Repeat mode settings.
    pub repeat_mode: RepeatMode,
    /// Number of repetitions when `repeat_mode == Count`.
    pub repeat_count: i64,
    /// Remaining count for repeat.
    pub repeat_remaining: i64,
    /// Tracks the last random song played to avoid consecutive repetitions.
    pub last_random_song: Option<String>,
    /// Vote-to-skip tracking for the currently playing song.
    pub vote_skip_voters: HashSet<String>,
    pub vote_active: bool,
    /// Bot-level request counter used by `!sr` (`SongRequestBot._request_counter`).
    pub request_counter: i64,
    /// Bot start time for uptime tracking.
    pub start_time: Instant,
}

impl BotState {
    /// Creates a fresh state with all defaults (repeat off, no votes).
    pub fn new() -> Self {
        Self {
            repeat_mode: RepeatMode::Off,
            repeat_count: 1,
            repeat_remaining: 0,
            last_random_song: None,
            vote_skip_voters: HashSet::new(),
            vote_active: false,
            request_counter: 0,
            start_time: Instant::now(),
        }
    }

    /// Registers a vote to skip the currently playing song. Returns `true` if
    /// the required number of votes was reached.
    pub fn process_vote(&mut self, username: &str, required_count: usize) -> bool {
        self.vote_skip_voters.insert(username.to_lowercase());
        self.vote_skip_voters.len() >= required_count
    }

    /// Resets vote tracking for a new song.
    pub fn reset_votes(&mut self) {
        self.vote_skip_voters.clear();
        self.vote_active = false;
    }
}

impl Default for BotState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vote_counts_until_threshold() {
        let mut s = BotState::new();
        assert!(!s.process_vote("alice", 3));
        assert!(!s.process_vote("bob", 3));
        assert!(s.process_vote("carol", 3));
        // Same user voting again does not add a voter.
        assert!(s.process_vote("alice", 3));
        assert_eq!(s.vote_skip_voters.len(), 3);
    }

    #[test]
    fn reset_votes_clears() {
        let mut s = BotState::new();
        s.process_vote("alice", 3);
        s.vote_active = true;
        s.reset_votes();
        assert!(s.vote_skip_voters.is_empty());
        assert!(!s.vote_active);
    }
}
