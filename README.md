# melos-rust

A Rust port of [melos](https://github.com/dilidin2/melos) — a Twitch chat bot for requesting and playing music directly in your stream via chat commands.

This is a standalone executable. Unlike the Python original (which used CWD-relative paths and a virtualenv), the Rust port uses standard XDG system paths and a single external dependency (`yt-dlp`), so it runs from any working directory.

## Features

- 🎵 **Song Requests** — type `!sr <song name>` (or a YouTube URL) in chat to queue a song
- 📻 **YouTube Music Downloading** — downloads from YouTube via the `yt-dlp` CLI (Music category only, max 15 min)
- 🔊 **Audio Playback** — real-time playback with `rodio` (the original used Pygame)
- 🗳️ **Democratic Skip** — 3 different users can vote `!vote` to skip the current song
- 📋 **Persistent Queue** — queue survives restarts (atomic JSON writes)
- 🎲 **Random Playback** — plays random songs from the library when the queue is idle
- 📊 **Analytics** — tracks requests, plays, top songs, and top users
- 📁 **Playlists** — create and manage custom playlists with `!pump` for random batch queuing
- 👑 **Admin Commands** — blacklist users, trusted-channel whitelist, queue management, skip, volume
- 🛡️ **Trusted Channel Whitelist** — restrict downloads to specific YouTube channels (opt-in)
- 🔁 **Repeat Modes** — off, count-based, or infinite repeat
- 💾 **Local File Matching** — word-boundary matching on disk avoids re-downloading known songs
- 🏷️ **Duplicate Detection** — LRU cache (100 entries) prevents redundant downloads
- 🔗 **URL-aware local matching** — a requested URL is checked against the local library first, so already-downloaded songs are recognized by URL (Rust-only extension)
- ⚡ **Non-blocking chat** — every command runs in its own task, so a slow `!sr` precheck never blocks `!skip`, `!playlist`, or any other message (the Python original blocked the read loop)

## Requirements

- Rust toolchain (`cargo`)
- [`yt-dlp`](https://github.com/yt-dlp/yt-dlp) on `PATH` (the bot shells out to the CLI, e.g. `/usr/bin/yt-dlp`)
- A Twitch account (bot account recommended) and a target channel

## Building

```bash
cargo build --release
# binary: target/release/melos
```

Run the test suite (unit tests for queue, persistence, analytics, playlists, EventSub parsing, sanitization, ...):

```bash
cargo test
```

## File layout (XDG)

The executable works from any directory. All state lives in standard system paths (honors `$XDG_CONFIG_HOME` / `$XDG_DATA_HOME` overrides):

```
~/.config/melos/
├── config.json            # configuration (see below)
├── tokens.json            # cached Twitch OAuth tokens (auto-created)
└── data/
    ├── queue.json         # persisted request queue
    ├── blacklist.json     # blacklisted users
    ├── trusted_channels.json
    ├── stats.json         # analytics data
    └── <username>.json    # per-user playlists
~/.local/share/melos/
└── downloads/             # music library (audio files)
```

> The Python original stored these under the project directory (`./data`, `./downloads`, `./tokens.json`). A one-time migration copied the existing library (369+ files) and state into the XDG locations.

## Configuration

`~/.config/melos/config.json` is the single source of truth (no environment variables). Same format as the Python original:

```json
{
  "twitch": {
    "target_channel": "your_twitch_channel",
    "admin_users": ["your_twitch_channel", "admin_user_1"]
  },
  "song": {
    "max_duration_seconds": 900,
    "audio_quality": 192,
    "audio_format": "mp3"
  },
  "download": {
    "download_dir": "./downloads",
    "youtube_category": "Music",
    "channel_whitelist_enabled": false
  },
  "queue": { "max_size": 50 },
  "vote": { "required_count": 3 },
  "playlist": { "max_pompa_songs": 5, "pompa_cooldown_minutes": 15 },
  "dashboard": { "enabled": true, "port": 8070, "host": "0.0.0.0" },
  "logging": { "level": "INFO", "file": "twitch_sr.log" }
}
```

Missing keys fall back to the same hardcoded defaults as the Python original.

## Authentication

On first run (or after deleting `tokens.json`), the bot prints a URL and a code:

```
Twitch Device Code Flow — go to https://www.twitch.tv/activate and enter code: ABCD-1234
```

Log in with the account that should represent the bot (a separate bot account is recommended), enter the code, and authorize. Tokens are cached in `~/.config/melos/tokens.json` and auto-refreshed. The bot always listens to the channel set in `target_channel`, regardless of which account authenticates.

## Usage

```bash
./target/release/melos
```

The bot connects to the channel, restores any persisted queue, and starts listening. `Ctrl+C` (or SIGTERM) triggers a graceful shutdown (queue persisted, state saved).

## Commands

### Music Requests & Playback

| Command | Description |
|---------|-------------|
| `!sr <query>` | Request a song (title or YouTube URL) |
| `!random [N]` | Play N random songs from the library |
| `!vote` | Vote to skip the current song (needs 3 different users) |
| `!duration <song>` | Show song duration |
| `!when` | Estimate when your next song will play |
| `!next` | Show the next song in the queue |
| `!queue_info` | Show queue stats (count, estimated duration, repeat status) |
| `!ops` | Remove the last song you added from the queue |

### Playback Control (admin)

| Command | Description |
|---------|-------------|
| `!volume <0-100>` | Set volume level |
| `!pause` | Pause playback |
| `!resume` | Resume playback |
| `!repeat [N]` | Repeat the current song N times (no arg = infinite) |
| `!repeat_off` | Disable repeat mode |

### Playlists

| Command | Description |
|---------|-------------|
| `!create <name>` | Create a new playlist |
| `!playlist [name] [page]` | List your playlists or show songs in one |
| `!add <playlist> <song>` | Add a song to a playlist (matches local files) |
| `!remove <playlist> <pos/name>` | Remove a song by position or name |
| `!move <playlist> <p1> <p2>` | Swap two songs in a playlist |
| `!clear <playlist>` | Clear all songs from a playlist |
| `!pump <playlist> [N]` | Queue N random songs from a playlist (sliding window) |

### Admin

| Command | Description |
|---------|-------------|
| `!blacklist <user>` | Blacklist a user (blocks song requests) |
| `!unblacklist <user>` | Remove a user from the blacklist |
| `!blacklist_list` | Show all blacklisted users |
| `!trust_channel <query_or_url>` | Add a YouTube channel to the trusted whitelist |
| `!untrust_channel <channel_id>` | Remove a channel from the trusted whitelist |
| `!trusted_channels` | List all trusted channels with names and IDs |
| `!skip` | Skip the current song |
| `!remove_queue <pos>` | Remove a specific position from the queue |
| `!clear_queue` | Clear the entire queue |
| `!delete <query>` | Delete a file from the download library |

Admin users are configured via `twitch.admin_users` in `config.json`.

### Analytics

| Command | Description |
|---------|-------------|
| `!stats` | Show general bot statistics (total, today, this week) |
| `!top_songs [N]` | Show top N most requested songs |
| `!top_users [N]` | Show top N most active users |
| `!history [N]` | Show last N songs played |

### Utility

| Command | Description |
|---------|-------------|
| `!help [cmd]` | Show help or details for a specific command |
| `!version` | Show bot version |
| `!uptime` | Show how long the bot has been running |

## Architecture

```
melos-rust/
├── Cargo.toml                          # workspace manifest
└── crates/
    ├── melos/
    │   └── src/main.rs                 # entry point — wires all components, runs the bot
    └── melos-core/
        └── src/
            ├── lib.rs                  # SongRequest, RequestQueue, DuplicateCache,
            │                           # QueuePersistence, Analytics, PlaylistManager,
            │                           # AnalyticsCommands (port of main_core.py + friends)
            ├── bot.rs                  # SongRequestBot: precheck, queue processing,
            │                           # random-when-idle, vote-to-skip, repeat modes
            ├── twitch_handler.rs       # EventSub chat (WebSocket + Helix REST) +
            │                           # OAuth device flow + reconnect supervisor
            ├── eventsub.rs             # EventSub WebSocket client
            │                           # (wss://eventsub.wss.twitch.tv/ws)
            ├── music_downloader.rs     # yt-dlp CLI wrapper: search, precheck, download,
            │                           # local file matching, rejection classification
            ├── audio_player.rs         # rodio playback (port of the Pygame mixer)
            ├── command_processor.rs    # regex command router + permission checks
            ├── commands.rs             # command handler groups (music, playlists, admin,
            │                           # analytics, utility)
            ├── config.rs               # config.json loader (dot-path lookup + defaults)
            ├── paths.rs                # XDG path resolution
            ├── state.rs                # shared bot state (volume, repeat, playing song)
            ├── chat_message.rs         # chat message formatting
            └── admin_handler.rs        # blacklist / trusted-channel persistence
```

### Key design decisions

- **Non-blocking command dispatch** — `route_chat_message` spawns a tokio task per command and returns immediately, so the EventSub event loop never stalls while a `!sr` precheck (yt-dlp) runs.
- **EventSub, not IRC** — chat is received via the `channel.chat.message` EventSub subscription (WebSocket + REST, the same method visema-rust uses) and sent via the Send Chat Message API (`POST /helix/chat/messages`). Subscriptions do not survive a connection drop, so a supervisor task reconnects and re-subscribes with exponential backoff until shutdown.
- **Shared state** — all mutable components are `Arc<Mutex<T>>` (or `Arc<dyn Trait>` for senders/handlers), mirroring the original's DI wiring in `run.py` without global state.
- **yt-dlp CLI** — instead of embedding the Python library, the bot invokes the `yt-dlp` CLI (`--dump-json` for metadata/search, download for audio). This keeps the Rust binary standalone.
- **Case-sensitive YouTube IDs** — only the command prefix is lowercased for matching; the query preserves its original case, so URLs like `https://youtu.be/_3DSA0hHPOw` are not corrupted.
- **Startup race** — the queue processor waits until the EventSub connection is established (and subscribed) before processing restored requests, so the first announcement is never lost.
- **Atomic persistence** — queue saves use temp file + rename, matching the original.

### Not ported (out of scope)

- The FastAPI dashboard (`dashboard/api.py`) — if `dashboard.enabled` is set, the bot logs a notice and starts without it.
- `setproctitle` (the original renames its process to "melos").

## Differences vs the Python original

| Aspect | Python | Rust |
|--------|--------|------|
| Paths | CWD-relative (`./data`, `./downloads`) | XDG (`~/.config/melos`, `~/.local/share/melos`) |
| Audio playback | Pygame mixer | `rodio` |
| YouTube download | `yt-dlp` Python library | `yt-dlp` CLI |
| Chat transport | `twitchAPI` (IRC) | EventSub WebSocket + Send Chat Message API (`tokio-tungstenite` + `reqwest`) |
| Command handling | sequential (a slow `!sr` blocked the read loop) | non-blocking (one task per command) |
| URL requests | re-downloaded even if the file already existed | checked against the local library first |
| Config source | `config.json` + `.env` overrides | `config.json` only |

## License

MIT