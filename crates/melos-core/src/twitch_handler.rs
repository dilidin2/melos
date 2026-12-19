//! Port of `main/twitch_handler.py` — EventSub edition.
//!
//! Manages the connection to Twitch chat via **EventSub** (the same method
//! visema-rust uses), not IRC:
//!
//! - chat is received on the EventSub WebSocket
//!   (`wss://eventsub.wss.twitch.tv/ws`) through a `channel.chat.message`
//!   subscription created over REST and bound to the session ID;
//! - messages are sent with the Send Chat Message API
//!   (`POST /helix/chat/messages`).
//!
//! Faithful to the original behavior, except authentication:
//! - Auth is delegated to the shared `twitch-auth` crate (single token store
//!   at `~/.local/state/argus/tokens/`, rotating refresh, file lock).
//!   melos uses the bot account when present, else the broadcaster account.
//!   There is no local Device Code Flow: login happens via `twitch-auth`
//!   (CLI or the Argus hub).
//! - `!sr <query>` goes to the song-request callback; every other command is
//!   handed to the [`CommandProcessor`].
//!
//! Differences vs the IRC version of this port:
//! - No IRC protocol at all (no CAP/PASS/NICK/JOIN/PRIVMSG): the bot never
//!   "joins" the channel, it subscribes to `channel.chat.message`.
//! - Subscriptions do not survive a connection drop, so a supervisor task
//!   reconnects and re-subscribes with exponential backoff until
//!   [`TwitchHandler::disconnect`] is called.
//! - The scopes requested by the Device Code Flow are
//!   `user:read:chat user:write:chat` (the current names, same as
//!   visema-rust). Tokens authorized with the legacy `chat:read chat:edit`
//!   names keep working: the API still accepts them, and a refresh without a
//!   scope parameter preserves the original scopes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::command_processor::CommandProcessor;
use crate::eventsub::{EventSub, EventSubEvent};

const HELIX_BASE: &str = "https://api.twitch.tv/helix";

/// A `websocket_disconnected` subscription younger than this is left alone:
/// bots that recover via `reconnect_url` (lexis, kairos) reconnect within
/// seconds, so a subscription disconnected for minutes is abandoned.
const STALE_SUB_MIN_AGE_SECS: i64 = 300;

/// A sender that can post a message to a Twitch channel. Implemented by
/// [`TwitchHandler`]; kept as a trait so the bot can be tested with a fake.
#[async_trait]
pub trait MessageSender: Send + Sync {
    async fn send_message(&self, channel_id: &str, message: &str) -> bool;
}

/// The `!sr` handler. Implemented by the bot.
#[async_trait]
pub trait SongRequestHandler: Send + Sync {
    async fn handle_song_request(&self, query: &str, username: &str, channel_id: &str);
}

/// Why a Helix call failed.
#[derive(Debug)]
pub enum HelixError {
    /// HTTP 401 — the token is expired or was invalidated server-side
    /// (recoverable by refreshing).
    Unauthorized,
    /// Network failure or malformed response (not recoverable here).
    Other(String),
}

/// Minimal Helix REST client bound to the bot's token pair.
///
/// Mirrors visema-rust's `Helix`: every request carries the
/// `Authorization: Bearer <token>` and `Client-Id` headers; on HTTP 401 the
/// access token is refreshed once (the refresh token is rotated and
/// persisted) and the request retried.
pub struct HelixClient {
    http: reqwest::Client,
    client_id: String,
    access_token: Arc<std::sync::Mutex<String>>,
    refresh_token: Arc<std::sync::Mutex<String>>,
    /// Which fleet account this client authenticates as (token store side).
    account: twitch_auth::Account,
}

impl HelixClient {
    pub fn new(client_id: String, account: twitch_auth::Account) -> Self {
        Self {
            http: reqwest::Client::new(),
            client_id,
            access_token: Arc::new(std::sync::Mutex::new(String::new())),
            refresh_token: Arc::new(std::sync::Mutex::new(String::new())),
            account,
        }
    }

    /// Replaces the token pair (after acquisition, a refresh, or re-auth).
    pub fn set_tokens(&self, access: String, refresh: String) {
        *self.access_token.lock().unwrap() = access;
        *self.refresh_token.lock().unwrap() = refresh;
    }

    /// The fleet account this client authenticates as.
    pub fn account(&self) -> twitch_auth::Account {
        self.account
    }

    /// Refreshes via the shared twitch-auth store (lock + rotate + atomic
    /// write) and updates the in-memory access token.
    pub async fn refresh(&self) -> Result<String, String> {
        let data = twitch_auth::refresh_async(self.account)
            .await
            .map_err(|e| format!("token refresh failed: {e}"))?;
        self.set_tokens(data.access_token.clone(), data.refresh_token);
        Ok(data.access_token)
    }

    /// Executes a Helix request WITHOUT refreshing the token on HTTP 401, so
    /// the caller can distinguish a rejected token from other failures.
    async fn raw_call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, HelixError> {
        let token = self.access_token.lock().unwrap().clone();
        let url = format!("{HELIX_BASE}{path}");
        let mut req = self
            .http
            .request(method, &url)
            .bearer_auth(&token)
            .header("Client-Id", self.client_id.as_str());
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| HelixError::Other(format!("request failed: {e}")))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(HelixError::Unauthorized);
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(HelixError::Other(format!("HTTP {status}: {text}")));
        }

        // 204 No Content (e.g. a successful chat message) has no body.
        if resp.content_length() == Some(0) {
            return Ok(serde_json::Value::Null);
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|e| HelixError::Other(format!("response is not valid JSON: {e}")))
    }

    /// Executes a Helix request, refreshing the token once on HTTP 401.
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        match self.raw_call(method.clone(), path, body).await {
            Ok(v) => Ok(v),
            Err(HelixError::Unauthorized) => {
                tracing::warn!("Helix 401 on {path} — refreshing token and retrying once");
                // refresh() persists the new pair and updates the in-memory
                // access token before returning.
                self.refresh().await?;
                match self.raw_call(method, path, body).await {
                    Ok(v) => Ok(v),
                    Err(HelixError::Unauthorized) => {
                        Err("still unauthorized after token refresh".into())
                    }
                    Err(HelixError::Other(msg)) => Err(msg),
                }
            }
            Err(HelixError::Other(msg)) => Err(msg),
        }
    }

    /// Resolves the authenticated user (`GET /users` with no params), without
    /// refreshing the token on 401 (the caller drives the refresh fallback).
    /// Returns `(login, id)`.
    pub async fn get_me_raw(&self) -> Result<(String, String), HelixError> {
        let v = self.raw_call(reqwest::Method::GET, "/users", None).await?;
        let user = v
            .get("data")
            .and_then(|d| d.get(0))
            .ok_or_else(|| HelixError::Other("no user in /helix/users response".into()))?;
        let login = user
            .get("login")
            .and_then(|l| l.as_str())
            .ok_or_else(|| HelixError::Other("no login in user response".into()))?
            .to_string();
        let id = user
            .get("id")
            .and_then(|i| i.as_str())
            .ok_or_else(|| HelixError::Other("no id in user response".into()))?
            .to_string();
        Ok((login, id))
    }

    /// Resolves a user's numeric ID from their login name
    /// (`GET /users?login=<login>`).
    pub async fn get_user_id_by_login(&self, login: &str) -> Result<String, String> {
        let path = format!("/users?login={login}");
        let v = self.call(reqwest::Method::GET, &path, None).await?;
        v.get("data")
            .and_then(|d| d.get(0))
            .and_then(|u| u.get("id"))
            .and_then(|i| i.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| format!("channel '{login}' not found"))
    }

    /// Creates an EventSub subscription bound to a WebSocket session
    /// (`POST /eventsub/subscriptions`, transport = websocket).
    /// Returns the subscription ID.
    pub async fn create_eventsub_websocket_subscription(
        &self,
        event_type: &str,
        condition: &serde_json::Value,
        session_id: &str,
    ) -> Result<String, String> {
        let body = serde_json::json!({
            "type": event_type,
            "version": "1",
            "condition": condition,
            "transport": {
                "method": "websocket",
                "session_id": session_id,
            },
        });
        let v = self
            .call(reqwest::Method::POST, "/eventsub/subscriptions", Some(&body))
            .await?;
        v.get("data")
            .and_then(|d| d.get(0))
            .and_then(|s| s.get("id"))
            .and_then(|i| i.as_str())
            .map(|s| s.to_string())
            .ok_or("no subscription id in response".into())
    }

    /// Lists all of the authenticated user's EventSub subscriptions
    /// (`GET /eventsub/subscriptions`), following `pagination.cursor`:
    /// Twitch does not guarantee a page size, so a single response can
    /// silently hide stale subs on later pages. Returns a combined
    /// `{"data": [...]}` value.
    pub async fn list_eventsub_subscriptions(&self) -> Result<serde_json::Value, String> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let path = match &after {
                Some(cursor) => format!("/eventsub/subscriptions?first=100&after={cursor}"),
                None => "/eventsub/subscriptions?first=100".to_string(),
            };
            let v = self.call(reqwest::Method::GET, &path, None).await?;
            if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                all.extend(arr.iter().cloned());
            }
            let cursor = v
                .get("pagination")
                .and_then(|p| p.get("cursor"))
                .and_then(|c| c.as_str())
                .filter(|c| !c.is_empty());
            match cursor {
                Some(c) => after = Some(c.to_string()),
                None => break,
            }
        }
        Ok(serde_json::json!({ "data": all }))
    }

    /// Deletes an EventSub subscription (`DELETE /eventsub/subscriptions?id=...`).
    pub async fn delete_eventsub_subscription(&self, id: &str) -> Result<(), String> {
        self.call(
            reqwest::Method::DELETE,
            &format!("/eventsub/subscriptions?id={id}"),
            None,
        )
        .await?;
        Ok(())
    }

    /// Sends a message to the channel chat (Send Chat Message API).
    pub async fn send_chat_message(
        &self,
        broadcaster_id: &str,
        sender_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let body = serde_json::json!({
            "broadcaster_id": broadcaster_id,
            "sender_id": sender_id,
            "message": message,
        });
        self.call(reqwest::Method::POST, "/chat/messages", Some(&body))
            .await?;
        Ok(())
    }
}

/// Manages the Twitch connection and chat commands.
///
/// The `!sr` callback and the command processor are set *after* construction
/// (the original does `twitch_handler.set_command_callback(...)` once the bot
/// exists), so they live behind interior mutability to be settable through a
/// shared `Arc<TwitchHandler>`.
pub struct TwitchHandler {
    target_channel: String,
    command_prefix: String,
    sr_command: String,
    /// Helix REST client (token pair kept in memory, refreshed on 401).
    helix: Arc<HelixClient>,
    command_callback: Arc<std::sync::Mutex<Option<Arc<dyn SongRequestHandler>>>>,
    command_processor: Arc<std::sync::Mutex<Option<Arc<CommandProcessor>>>>,
    connected: Arc<AtomicBool>,
    /// In dry-run (test) mode messages are recorded here instead of sent.
    sent_messages: Arc<std::sync::Mutex<Vec<String>>>,
    dry_run: bool,
    /// The bot's own numeric user ID (resolved at connect time): used as
    /// `sender_id` for the Send Chat Message API and as `user_id` in the
    /// chat subscription condition.
    bot_user_id: Arc<std::sync::Mutex<Option<String>>>,
    /// The target channel's numeric user ID (resolved at connect time): used
    /// as `broadcaster_id` for the Send Chat Message API and as
    /// `broadcaster_user_id` in the chat subscription condition.
    channel_user_id: Arc<std::sync::Mutex<Option<String>>>,
    /// Set by [`TwitchHandler::disconnect`] to stop the EventSub supervisor
    /// loop.
    shutdown: Arc<AtomicBool>,
}

impl TwitchHandler {
    /// Creates a handler for the given channel. Auth comes from the shared
    /// twitch-auth store: client ID from the shared env, account preference
    /// bot-first. Errors when TWITCH_CLIENT_ID is not configured.
    pub fn new(target_channel: String) -> Result<Self, String> {
        let client_id = twitch_auth::store::client_id()
            .map_err(|e| format!("twitch client id not configured: {e}"))?;
        Ok(Self::with_client_id(client_id, target_channel))
    }

    /// Constructor with an explicit client ID (tests, dry runs).
    fn with_client_id(client_id: String, target_channel: String) -> Self {
        let account = twitch_auth::store::preferred_chat_account();
        Self {
            helix: Arc::new(HelixClient::new(client_id, account)),
            target_channel,
            command_prefix: "!".to_string(),
            sr_command: "sr".to_string(),
            command_callback: Arc::new(std::sync::Mutex::new(None)),
            command_processor: Arc::new(std::sync::Mutex::new(None)),
            connected: Arc::new(AtomicBool::new(false)),
            sent_messages: Arc::new(std::sync::Mutex::new(Vec::new())),
            dry_run: false,
            bot_user_id: Arc::new(std::sync::Mutex::new(None)),
            channel_user_id: Arc::new(std::sync::Mutex::new(None)),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Test/dry-run constructor: messages are recorded, not sent.
    #[cfg(test)]
    pub fn new_dry_run(target_channel: &str) -> Self {
        let mut h = Self::with_client_id("test-client".to_string(), target_channel.to_string());
        h.dry_run = true;
        h
    }

    /// Sets the callback invoked for `!sr <query>`.
    pub fn set_command_callback(&self, callback: Arc<dyn SongRequestHandler>) {
        *self.command_callback.lock().unwrap() = Some(callback);
    }

    /// Sets the command processor invoked for every non-`!sr` command.
    pub fn set_command_processor(&self, processor: Arc<CommandProcessor>) {
        *self.command_processor.lock().unwrap() = Some(processor);
    }

    /// Returns the messages recorded in dry-run mode (test helper).
    #[cfg(test)]
    pub fn recorded_messages(&self) -> Vec<String> {
        self.sent_messages.lock().unwrap().clone()
    }

    // ── Connection ───────────────────────────────────────────────────────────

    /// Connects to Twitch: gets a valid token from the shared twitch-auth
    /// store (refreshing if stale), resolves the bot's and the channel's
    /// numeric user IDs, then starts the EventSub supervisor task, which
    /// connects the WebSocket, subscribes to `channel.chat.message` and
    /// reconnects on drops until [`TwitchHandler::disconnect`] is called.
    pub async fn connect(&self) -> bool {
        tracing::info!("Connecting to Twitch...");

        // ── Token acquisition (shared store) ────────────────────────────────
        // The twitch-auth crate owns the token pair; melos only consumes it.
        // No token means nobody has logged in yet: point the operator at the
        // login command instead of running a Device Flow here.
        let account = self.helix.account();
        let access_token = match twitch_auth::ensure_login_async(account).await {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("Twitch authentication failed for {account} account: {e}");
                return false;
            }
        };
        let refresh_token = twitch_auth::store::load(account)
            .map(|t| t.refresh_token)
            .unwrap_or_default();
        self.helix.set_tokens(access_token, refresh_token);

        if self.dry_run {
            self.connected.store(true, Ordering::SeqCst);
            tracing::info!("Dry-run: marked connected without a real socket");
            return true;
        }

        // ── Username resolution + token refresh ──────────────────────────────
        // Resolve the bot's own user (login + numeric id) from the token. The
        // id is needed as `sender_id` for the Send Chat Message API and as
        // `user_id` in the chat subscription condition. An expired/invalidated
        // access token (HTTP 401) is refreshed once through the shared store
        // before giving up; other failures (network) abort without prompting
        // re-authentication.
        let (bot_login, bot_user_id) = match self.helix.get_me_raw().await {
            Ok(me) => me,
            Err(HelixError::Other(e)) => {
                tracing::error!(
                    "Unable to resolve bot user from access token ({e})"
                );
                return false;
            }
            Err(HelixError::Unauthorized) => {
                tracing::warn!("Cached access token rejected (401) — refreshing token");
                match self.helix.refresh().await {
                    Ok(_) => match self.helix.get_me_raw().await {
                        Ok(me) => me,
                        Err(_) => {
                            tracing::error!("Token was refreshed but is still rejected");
                            return false;
                        }
                    },
                    Err(e) => {
                        tracing::error!(
                            "Token refresh failed ({e}) — the stored refresh token is \
                             dead; re-login required: twitch-auth login {account}"
                        );
                        return false;
                    }
                }
            }
        };
        *self.bot_user_id.lock().unwrap() = Some(bot_user_id.clone());
        tracing::info!("Bot user: {bot_login} (id={bot_user_id})");

        // ── Channel id resolution ────────────────────────────────────────────
        // The EventSub chat subscription condition needs the channel's
        // NUMERIC user id, not its name.
        let channel_user_id =
            match self.helix.get_user_id_by_login(&self.target_channel).await {
                Ok(id) => id,
                Err(e) => {
                    tracing::error!(
                        "Unable to resolve channel '{}' id: {e}",
                        self.target_channel
                    );
                    return false;
                }
            };
        *self.channel_user_id.lock().unwrap() = Some(channel_user_id.clone());
        tracing::info!("Channel: {} (id={channel_user_id})", self.target_channel);

        // ── EventSub supervisor ──────────────────────────────────────────────
        // Subscriptions do not survive a connection drop, so the supervisor
        // reconnects and re-subscribes with exponential backoff until
        // disconnect() is called. `connect()` returns as soon as the
        // supervisor is running; the queue processor waits on
        // is_connected(), which is set once the first subscription succeeds.
        let helix = Arc::clone(&self.helix);
        let callback = Arc::clone(&self.command_callback);
        let processor = Arc::clone(&self.command_processor);
        let prefix = self.command_prefix.clone();
        let sr = self.sr_command.clone();
        let connected = Arc::clone(&self.connected);
        let shutdown = Arc::clone(&self.shutdown);
        tokio::spawn(async move {
            run_eventsub_supervisor(
                helix,
                bot_user_id,
                channel_user_id,
                callback,
                processor,
                prefix,
                sr,
                connected,
                shutdown,
            )
            .await;
        });

        true
    }

    /// Routes a chat message to the `!sr` callback or the command processor.
    /// Split out for testability.
    ///
    /// Non-blocking: each command is dispatched to a background task, so a
    /// slow command (e.g. the `!sr` precheck, which runs yt-dlp) does not
    /// stall the event loop and other commands (skip, playlist, ...) keep
    /// getting processed.
    fn route_chat_message(
        prefix: &str,
        sr_command: &str,
        username: &str,
        message: &str,
        channel_id: &str,
        callback: Option<Arc<dyn SongRequestHandler>>,
        processor: Option<Arc<CommandProcessor>>,
    ) {
        // Lowercase is used ONLY to match the command prefix case-insensitively
        // (so "!SR", "!Sr", etc. all work). The query itself must preserve
        // case — YouTube video IDs are case-sensitive, so lowercasing the whole
        // message would corrupt URLs like "https://youtu.be/_3DSA0hHPOw".
        let lower = message.to_lowercase();
        let sr_pattern = format!("{prefix}{sr_command} ");
        if lower.starts_with(&sr_pattern) {
            // Extract the query from the ORIGINAL message (preserving case),
            // skipping the command prefix.
            let query = message[sr_pattern.len()..].trim();
            if !query.is_empty() {
                tracing::info!("Command received from {username}: !sr {query}");
                if let Some(cb) = callback {
                    let q = query.to_string();
                    let u = username.to_string();
                    let c = channel_id.to_string();
                    tokio::spawn(async move {
                        cb.handle_song_request(&q, &u, &c).await;
                    });
                }
            }
            return;
        }

        if let Some(proc) = processor {
            tracing::info!("Command received from {username}: {message}");
            let m = message.to_string();
            let u = username.to_string();
            let c = channel_id.to_string();
            tokio::spawn(async move {
                let _ = proc.process(&m, &u, &c).await;
            });
        }
    }

    // ── Public API ───────────────────────────────────────────────────────────

    /// Sends a message in the chat via the Send Chat Message API. The bot
    /// only ever posts to its own target channel, so the `channel_id`
    /// parameter (kept for the [`MessageSender`] trait) is not used: the
    /// numeric channel id resolved at connect time is the `broadcaster_id`.
    pub async fn send_message(&self, _channel_id: &str, message: &str) -> bool {
        if self.dry_run {
            self.sent_messages.lock().unwrap().push(message.to_string());
            return true;
        }
        let broadcaster = self.channel_user_id.lock().unwrap().clone();
        let sender = self.bot_user_id.lock().unwrap().clone();
        let (Some(broadcaster), Some(sender)) = (broadcaster, sender) else {
            tracing::warn!("Not connected to Twitch; cannot send message");
            return false;
        };
        match self.helix.send_chat_message(&broadcaster, &sender, message).await {
            Ok(()) => {
                tracing::debug!("Sent chat message to #{}", self.target_channel);
                true
            }
            Err(e) => {
                tracing::error!("Failed to send chat message: {e}");
                false
            }
        }
    }

    /// Disconnects from Twitch: stops the EventSub supervisor loop (the
    /// WebSocket is closed when its task ends) and clears the connection
    /// flag.
    pub async fn disconnect(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.connected.store(false, Ordering::SeqCst);
        tracing::info!("Disconnected from Twitch");
    }

    /// Returns `true` if connected.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl MessageSender for TwitchHandler {
    async fn send_message(&self, channel_id: &str, message: &str) -> bool {
        TwitchHandler::send_message(self, channel_id, message).await
    }
}

/// EventSub supervisor loop: connect → subscribe → dispatch events until the
/// connection drops → back off → reconnect. Twitch does not persist
/// subscriptions across connections, so every (re)connect re-subscribes.
/// Runs until the `shutdown` flag is set by [`TwitchHandler::disconnect`].
#[allow(clippy::too_many_arguments)]
async fn run_eventsub_supervisor(
    helix: Arc<HelixClient>,
    bot_user_id: String,
    channel_user_id: String,
    command_callback: Arc<std::sync::Mutex<Option<Arc<dyn SongRequestHandler>>>>,
    command_processor: Arc<std::sync::Mutex<Option<Arc<CommandProcessor>>>>,
    prefix: String,
    sr_command: String,
    connected: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    let mut backoff_secs: u64 = 1;

    // Startup cleanup: a previous process (crash, restart) can leave
    // disconnected subscriptions behind, and live ones bound to dead
    // sessions keep the cap of 3 enabled/pending subscriptions per
    // type+condition full, blocking this process with HTTP 429
    // "maximum subscriptions with type and condition exceeded".
    reap_stale_chat_subscriptions(&helix, "channel.chat.message", &channel_user_id, &bot_user_id)
        .await;

    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let mut conn = match EventSub::connect().await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("EventSub connection error: {e}");
                connected.store(false, Ordering::SeqCst);
                sleep_backoff(backoff_secs).await;
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }
        };

        // Subscribe to channel.chat.message, bound to this session. The
        // condition carries the channel being listened to
        // (`broadcaster_user_id`) and the bot account that "joins" the chat
        // (`user_id`).
        let condition = serde_json::json!({
            "broadcaster_user_id": channel_user_id,
            "user_id": bot_user_id,
        });
        match helix
            .create_eventsub_websocket_subscription(
                "channel.chat.message",
                &condition,
                &conn.session_id(),
            )
            .await
        {
            Ok(id) => {
                connected.store(true, Ordering::SeqCst);
                backoff_secs = 1;
                tracing::info!("Subscribed to chat messages (sub_id={id})");
                tracing::info!("Listening to chat via EventSub (channel {channel_user_id})");
            }
            Err(e) => {
                tracing::error!("Failed to subscribe to chat messages: {e}");
                connected.store(false, Ordering::SeqCst);
                // This session is abandoned: drop any sub still bound to
                // a session this process created (even `enabled` ones)
                // and stale disconnected subs, before backing off, so the
                // next attempt does not hit the 3-per-condition cap.
                reap_own_session_subscriptions(&helix, &conn.session_ids()).await;
                reap_stale_chat_subscriptions(&helix, "channel.chat.message", &channel_user_id, &bot_user_id)
                    .await;
                sleep_backoff(backoff_secs).await;
                backoff_secs = (backoff_secs * 2).min(60);
                continue;
            }
        }

        // Dispatch events until the connection drops. When the socket dies,
        // the reader task ends and the event channel closes, so
        // `recv_event` returns `None`.
        loop {
            let Some(event) = conn.recv_event().await else {
                break;
            };
            match event {
                EventSubEvent::ChatMessage(c) => {
                    // EventSub delivers the bot's own messages back (unlike
                    // IRC, which never echoed the bot's own PRIVMSGs): skip
                    // them so the bot never processes its own output, matching
                    // the original behavior.
                    if c.chatter_user_id == bot_user_id {
                        continue;
                    }
                    let cb = command_callback.lock().unwrap().clone();
                    let proc = command_processor.lock().unwrap().clone();
                    // Non-blocking: route_chat_message spawns each command as
                    // a task and returns immediately, so the event loop keeps
                    // processing new messages even while a slow command
                    // (e.g. a !sr precheck) runs.
                    TwitchHandler::route_chat_message(
                        &prefix,
                        &sr_command,
                        &c.chatter_user_login,
                        &c.message,
                        &channel_user_id,
                        cb,
                        proc,
                    );
                }
            }
        }

        connected.store(false, Ordering::SeqCst);
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        // The session is dead: free its subscriptions now instead of
        // waiting for Twitch to flip them to `websocket_disconnected`,
        // otherwise a reconnect while the cap is full 429s for minutes.
        reap_own_session_subscriptions(&helix, &conn.session_ids()).await;
        tracing::info!("EventSub disconnected — reconnecting...");
        sleep_backoff(backoff_secs).await;
        backoff_secs = (backoff_secs * 2).min(60);
    }
}

/// Deletes every subscription bound to one of the given session IDs,
/// whatever its status. Only call this when those sessions are known
/// dead (subscribe failed, or the reader ended): it frees the
/// 3-enabled/pending-per-condition cap immediately, including subs
/// Twitch still reports as `enabled`, and never touches subscriptions
/// owned by other processes (their session IDs are not in the list).
///
/// Best-effort: listing or deleting failures are logged and skipped.
async fn reap_own_session_subscriptions(
    helix: &HelixClient,
    session_ids: &[String],
) {
    if session_ids.is_empty() {
        return;
    }
    let listing = match helix.list_eventsub_subscriptions().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Could not list EventSub subscriptions for own-session cleanup: {e}");
            return;
        }
    };
    let Some(subs) = listing.get("data").and_then(|d| d.as_array()) else {
        return;
    };
    for s in subs {
        let Some(session_id) = s
            .get("transport")
            .and_then(|t| t.get("session_id"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        if !session_ids.iter().any(|id| id == session_id) {
            continue;
        }
        let Some(id) = s.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        match helix.delete_eventsub_subscription(id).await {
            Ok(()) => tracing::info!(
                "Reaped own EventSub subscription {id} (dead session_id={session_id})"
            ),
            Err(e) => {
                tracing::warn!("Could not delete own EventSub subscription {id}: {e}")
            }
        }
    }
}

async fn sleep_backoff(secs: u64) {
    tokio::time::sleep(Duration::from_secs(secs)).await;
}

/// Deletes abandoned chat-message subscriptions: same type and condition,
/// status `websocket_disconnected`, disconnected for at least
/// [`STALE_SUB_MIN_AGE_SECS`].
///
/// Stale subs left by a dead process can block new subscriptions with
/// HTTP 429 once they keep the 3-per-condition cap full. The age is
/// measured from `transport.disconnected_at` (when the WebSocket was
/// lost), not `connected_at` (when the session started): a fresh session
/// that died immediately must not wait 5 minutes to be reaped, and an
/// old session that just dropped must not be reaped instantly. The
/// threshold also protects bots that are mid-reconnect via
/// `reconnect_url`: they reconnect within seconds, so only
/// subscriptions disconnected for minutes are touched.
///
/// Best-effort: listing or deleting failures are logged and skipped.
async fn reap_stale_chat_subscriptions(
    helix: &HelixClient,
    event_type: &str,
    broadcaster_user_id: &str,
    bot_user_id: &str,
) {
    let listing = match helix.list_eventsub_subscriptions().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Could not list EventSub subscriptions for stale cleanup: {e}");
            return;
        }
    };
    let stale = stale_subscriptions(
        &listing,
        event_type,
        broadcaster_user_id,
        bot_user_id,
        chrono::Utc::now(),
    );
    for (id, disconnected_at) in stale {
        match helix.delete_eventsub_subscription(&id).await {
            Ok(()) => tracing::info!(
                "Reaped stale EventSub subscription {id} (disconnected_at={disconnected_at})"
            ),
            Err(e) => {
                tracing::warn!("Could not delete stale EventSub subscription {id}: {e}")
            }
        }
    }
}

/// Picks the subscriptions to delete from a `GET /eventsub/subscriptions`
/// listing: same type and condition, status `websocket_disconnected`, and
/// `transport.disconnected_at` older than [`STALE_SUB_MIN_AGE_SECS`] (a
/// missing timestamp counts as abandoned). Returns `(id, disconnected_at)`
/// pairs.
fn stale_subscriptions(
    listing: &serde_json::Value,
    event_type: &str,
    broadcaster_user_id: &str,
    bot_user_id: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, String)> {
    let min_age = chrono::Duration::seconds(STALE_SUB_MIN_AGE_SECS);
    listing
        .get("data")
        .and_then(|d| d.as_array())
        .map(|subs| {
            subs.iter()
                .filter_map(|s| {
                    let same_type_condition = s.get("type").and_then(|t| t.as_str())
                        == Some(event_type)
                        && s.get("condition").is_some_and(|c| {
                            c.get("broadcaster_user_id").and_then(|v| v.as_str())
                                == Some(broadcaster_user_id)
                                && c.get("user_id").and_then(|v| v.as_str()) == Some(bot_user_id)
                        });
                    if !same_type_condition
                        || s.get("status").and_then(|v| v.as_str())
                            != Some("websocket_disconnected")
                    {
                        return None;
                    }
                    let disconnected_at_raw = s
                        .get("transport")
                        .and_then(|t| t.get("disconnected_at"))
                        .and_then(|v| v.as_str());
                    let abandoned = match disconnected_at_raw
                        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                    {
                        Some(ts) => now.signed_duration_since(ts) >= min_age,
                        // No timestamp: treat as abandoned.
                        None => true,
                    };
                    if abandoned {
                        Some((
                            s.get("id")?.as_str()?.to_string(),
                            disconnected_at_raw.unwrap_or("?").to_string(),
                        ))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A song-request handler that reports each invocation over a channel, so
    /// tests can reliably wait for the (now asynchronous, task-spawned) call.
    struct FakeCb {
        tx: tokio::sync::mpsc::UnboundedSender<(String, String, String)>,
    }
    #[async_trait]
    impl SongRequestHandler for FakeCb {
        async fn handle_song_request(&self, q: &str, u: &str, c: &str) {
            let _ = self.tx.send((q.into(), u.into(), c.into()));
        }
    }

    fn make_fake_cb() -> (
        Arc<FakeCb>,
        tokio::sync::mpsc::UnboundedReceiver<(String, String, String)>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Arc::new(FakeCb { tx }), rx)
    }

    /// Waits (up to 5s) for the next callback invocation.
    async fn next_call(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String, String)>,
    ) -> (String, String, String) {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for callback")
            .expect("channel closed")
    }

    #[tokio::test]
    async fn dry_run_records_messages() {
        let h = TwitchHandler::new_dry_run("testchan");
        assert!(h.send_message("12345", "hello").await);
        assert_eq!(h.recorded_messages(), vec!["hello".to_string()]);
    }

    #[tokio::test]
    async fn route_sr_to_callback() {
        let (cb, mut rx) = make_fake_cb();
        TwitchHandler::route_chat_message("!", "sr", "alice", "!sr bella ciao", "12345", Some(cb), None);
        let (q, u, c) = next_call(&mut rx).await;
        assert_eq!(q, "bella ciao");
        assert_eq!(u, "alice");
        assert_eq!(c, "12345");
    }

    #[tokio::test]
    async fn route_sr_preserves_url_case() {
        // YouTube video IDs are case-sensitive. The command prefix match is
        // case-insensitive, but the query (URL) must keep its original case.
        let (cb, mut rx) = make_fake_cb();
        TwitchHandler::route_chat_message(
            "!",
            "sr",
            "dilidindilidon",
            "!sr https://youtu.be/_3DSA0hHPOw?si=c4em3IihKuDpNnnt",
            "12345",
            Some(cb),
            None,
        );
        let (q, u, _) = next_call(&mut rx).await;
        assert_eq!(q, "https://youtu.be/_3DSA0hHPOw?si=c4em3IihKuDpNnnt");
        assert_eq!(u, "dilidindilidon");
    }

    #[tokio::test]
    async fn route_sr_command_prefix_case_insensitive() {
        // "!SR" (uppercase command) must still route to the callback, and the
        // query must preserve its case.
        let (cb, mut rx) = make_fake_cb();
        TwitchHandler::route_chat_message("!", "sr", "alice", "!SR Bella Ciao", "12345", Some(cb), None);
        let (q, u, _) = next_call(&mut rx).await;
        assert_eq!(q, "Bella Ciao");
        assert_eq!(u, "alice");
    }

    #[tokio::test]
    async fn route_ignores_non_sr_message() {
        // A message that is not `!sr` must not invoke the song-request
        // callback (it is handed to the command processor instead, which is
        // None here).
        let (cb, mut rx) = make_fake_cb();
        // Keep a clone alive so the FakeCb (and its channel sender) isn't
        // dropped when route_chat_message returns early.
        let _keepalive = Arc::clone(&cb);
        TwitchHandler::route_chat_message("!", "sr", "alice", "hello world", "12345", Some(cb), None);
        // No callback should be invoked. Expect the timeout to fire (no
        // message within a short window).
        let result = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        assert!(result.is_err(), "expected no callback for a non-!sr message");
    }

    // ── stale subscription reaping ──────────────────────────────────────────

    fn sub_json(id: &str, status: &str, disconnected_at: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "type": "channel.chat.message",
            "status": status,
            "condition": {
                "broadcaster_user_id": "111",
                "user_id": "222",
            },
            "transport": {
                "method": "websocket",
                "session_id": "sess",
                "connected_at": "2026-12-15T10:00:00Z",
                "disconnected_at": disconnected_at,
            },
        })
    }

    fn reap(
        subs: &[serde_json::Value],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Vec<(String, String)> {
        stale_subscriptions(
            &serde_json::json!({ "data": subs }),
            "channel.chat.message",
            "111",
            "222",
            now,
        )
    }

    #[test]
    fn reap_removes_old_disconnected_sub() {
        let now =
            chrono::DateTime::parse_from_rfc3339("2026-12-15T22:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let old = sub_json("aaa", "websocket_disconnected", Some("2026-12-15T21:00:00Z"));
        let ids = reap(&[old], now);
        assert_eq!(ids, vec![("aaa".to_string(), "2026-12-15T21:00:00Z".to_string())]);
    }

    #[test]
    fn reap_keeps_recent_disconnected_sub() {
        // A bot mid-reconnect via reconnect_url must not lose its sub.
        let now =
            chrono::DateTime::parse_from_rfc3339("2026-12-15T22:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let young = sub_json("aaa", "websocket_disconnected", Some("2026-12-15T21:59:30Z"));
        assert!(reap(&[young], now).is_empty());
    }

    #[test]
    fn reap_ages_by_disconnected_at_not_connected_at() {
        // Regression: the session started at 10:00 (hours old), but it
        // only dropped 30s ago. Aging by connected_at reaped it instantly;
        // the grace period must run from disconnected_at.
        let now =
            chrono::DateTime::parse_from_rfc3339("2026-12-15T22:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let just_dropped = sub_json("aaa", "websocket_disconnected", Some("2026-12-15T21:59:30Z"));
        assert!(reap(&[just_dropped], now).is_empty());
    }

    #[test]
    fn reap_keeps_enabled_and_foreign_subs() {
        let now =
            chrono::DateTime::parse_from_rfc3339("2026-12-15T22:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let enabled = sub_json("aaa", "enabled", Some("2026-12-15T10:00:00Z"));
        let mut other_channel = sub_json("bbb", "websocket_disconnected", Some("2026-12-15T10:00:00Z"));
        other_channel["condition"]["broadcaster_user_id"] = serde_json::json!("999");
        let mut other_bot = sub_json("ccc", "websocket_disconnected", Some("2026-12-15T10:00:00Z"));
        other_bot["condition"]["user_id"] = serde_json::json!("999");
        let no_timestamp = sub_json("ddd", "websocket_disconnected", None);
        let ids = reap(&[enabled, other_channel, other_bot, no_timestamp], now);
        // Only the missing-timestamp one is reaped.
        assert_eq!(ids, vec![("ddd".to_string(), "?".to_string())]);
    }
}