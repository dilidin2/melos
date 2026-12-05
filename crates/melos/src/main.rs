//! Entry point for the `melos` executable — the Rust port of `run.py`.
//!
//! Headless: connects to Twitch, processes the request queue and plays
//! music. Ctrl+C / SIGTERM triggers a graceful shutdown (queue persisted,
//! state saved).
//!
//! XDG layout (see [`melos_core::paths`]):
//! - `~/.config/melos/` — `config.json`, `tokens.json`, `data/` (state)
//! - `~/.local/share/melos/` — `downloads/` (music library)

use std::sync::{Arc, Mutex};

use melos_core::admin_handler::AdminHandler;
use melos_core::audio_player::AudioPlayer;
use melos_core::bot::SongRequestBot;
use melos_core::chat_message::ChatMessage;
use melos_core::command_processor::CommandProcessor;
use melos_core::commands::{AdminCommands, MusicCommands, PlaylistCommands, UtilityCommands};
use melos_core::config::Config;
use melos_core::music_downloader::{ChannelWhitelist, MusicDownloader};
use melos_core::paths::MelosPaths;
use melos_core::state::BotState;
use melos_core::twitch_handler::{MessageSender, SongRequestHandler, TwitchHandler};
use melos_core::{Analytics, AnalyticsCommands, PlaylistManager, QueuePersistence};

/// Wraps the shared `AdminHandler` so it can satisfy the `ChannelWhitelist`
/// trait (needed by `MusicDownloader`) while still being shareable via
/// `Arc<Mutex<AdminHandler>>` (the handler is mutable state, shared with the
/// command objects).
struct SharedChannelWhitelist(Arc<Mutex<AdminHandler>>);

impl ChannelWhitelist for SharedChannelWhitelist {
    fn is_trusted_channel(&self, channel_id: &str) -> bool {
        self.0.lock().unwrap().is_trusted_channel(channel_id)
    }
}

fn main() {
    tracing_subscriber::fmt::init();

    // ── System paths (XDG layout, see module docs) ──────────────────────────
    let paths = MelosPaths::init();
    let state_dir = paths.config_dir.join("data");
    let download_dir = paths.data_dir.join("downloads");

    let config = Config::load(paths.config_dir.join("config.json").to_str().unwrap());

    // ── Shared components ────────────────────────────────────────────────────
    let admin_handler = Arc::new(Mutex::new(AdminHandler::new(state_dir.to_str().unwrap())));
    let music_downloader = Arc::new(MusicDownloader::new(
        Some(Box::new(SharedChannelWhitelist(Arc::clone(&admin_handler)))),
        download_dir.to_str().unwrap(),
    ));
    let audio_player = Arc::new(AudioPlayer::new());
    let twitch_handler = Arc::new(match TwitchHandler::new(config.target_channel.clone()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("melos: {e}");
            std::process::exit(1);
        }
    });
    let chat_message =
        Arc::new(ChatMessage::new(Arc::clone(&twitch_handler) as Arc<dyn MessageSender>));
    let bot_state = Arc::new(Mutex::new(BotState::new()));
    let analytics = Arc::new(Mutex::new(Analytics::new(state_dir.to_str().unwrap())));
    let playlist_manager = Arc::new(Mutex::new(PlaylistManager::new(state_dir.to_str().unwrap())));

    // ── The bot (creates its own request queue) ──────────────────────────────
    let mut bot = SongRequestBot::new(
        Arc::clone(&music_downloader),
        Arc::clone(&audio_player),
        Arc::clone(&twitch_handler),
        Arc::clone(&chat_message),
        Some(Arc::clone(&admin_handler)),
        config.max_queue_size,
        download_dir.to_str().unwrap().to_string(),
        config.target_channel.clone(),
        config.song_precheck_timeout,
        config.vote_required_count,
    );
    bot.set_analytics(Arc::clone(&analytics));
    // Attach the shared BotState so the bot and the command layer
    // read/write the same instance (repeat mode, votes).
    bot.set_bot_state(Arc::clone(&bot_state));
    // Persist the queue in the XDG state directory (the bot's default is the
    // CWD-relative "data/queue.json" from the Python original).
    bot.queue_persistence =
        QueuePersistence::new(state_dir.join("queue.json").to_str().unwrap());

    // ── Command objects (share the bot's queue + state) ───────────────────────
    let utility_commands = Arc::new(UtilityCommands::new(
        Some(bot.request_queue.clone()),
        Some(Arc::clone(&music_downloader)),
        "1.1.0".to_string(),
    ));
    let playlist_commands = Arc::new(PlaylistCommands::new(
        Arc::clone(&playlist_manager),
        bot.request_queue.clone(),
        Arc::clone(&music_downloader),
    ));
    let admin_commands = Arc::new(AdminCommands::new(
        Arc::clone(&admin_handler),
        Arc::clone(&audio_player),
        bot.request_queue.clone(),
        Arc::clone(&music_downloader),
    ));
    let analytics_commands = Arc::new(AnalyticsCommands::new(Arc::clone(&analytics)));
    let music_commands = Arc::new(MusicCommands::new(
        Arc::clone(&audio_player),
        bot.request_queue.clone(),
        Arc::clone(&music_downloader),
        download_dir.to_str().unwrap(),
        Arc::clone(&bot_state),
        config.vote_required_count,
    ));

    // ── Command processor ────────────────────────────────────────────────────
    let command_processor = Arc::new(CommandProcessor::new(
        Arc::clone(&playlist_manager),
        Arc::clone(&playlist_commands),
        Arc::clone(&admin_commands),
        Arc::clone(&analytics_commands),
        Arc::clone(&music_commands),
        Arc::clone(&utility_commands),
        Arc::clone(&music_downloader),
        Arc::clone(&bot_state),
        Arc::clone(&twitch_handler) as Arc<dyn MessageSender>,
        config.admin_users.clone(),
    ));

    // ── Wire bot ↔ processor ↔ twitch handler ────────────────────────────────
    bot.set_command_processor(Arc::clone(&command_processor));
    twitch_handler.set_command_processor(Arc::clone(&command_processor));

    let bot = Arc::new(bot);
    twitch_handler
        .set_command_callback(Arc::clone(&bot) as Arc<dyn SongRequestHandler>);

    let runtime = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");

    // ── Bot tasks ────────────────────────────────────────────────────────────
    let bot_for_task = Arc::clone(&bot);
    runtime.spawn(async move {
        bot_for_task.queue_processor().await;
    });

    // Clean shutdown on Ctrl+C / SIGTERM (the original installs signal
    // handlers for both and runs shutdown() once).
    let bot_for_signal = Arc::clone(&bot);
    runtime.spawn(async move {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("failed to install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("Shutdown signal received (Ctrl+C)");
            }
            _ = sigterm.recv() => {
                tracing::info!("Shutdown signal received (SIGTERM)");
            }
        }
        bot_for_signal.shutdown().await;
    });

    // Block on the run loop: connects to Twitch, waits for shutdown.
    runtime.block_on(bot.run());
}