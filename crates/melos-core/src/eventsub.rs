//! Twitch EventSub WebSocket client (current protocol).
//!
//! Speaks the EventSub WebSocket protocol directly
//! (`wss://eventsub.wss.twitch.tv/ws`):
//!
//! 1. connect → receive `session_welcome` (session ID at
//!    `payload.session.id`)
//! 2. subscribe via REST `POST /helix/eventsub/subscriptions` with
//!    `transport.method = "websocket"` and the session ID — there is no
//!    in-band `EVENTSUB_SUBSCRIBE` message anymore
//! 3. events arrive as `notification` messages: the event type is in
//!    `metadata.subscription_type`, the event data in `payload.event`
//!
//! `session_keepalive` messages arrive every ~10 seconds and are ignored.
//! When the connection drops, the caller reconnects and re-subscribes
//! (Twitch does not persist subscriptions across connections).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;

const EVENTSUB_WS_URL: &str = "wss://eventsub.wss.twitch.tv/ws";
const WELCOME_TIMEOUT: Duration = Duration::from_secs(10);

/// A chat message event (`channel.chat.message`).
#[derive(Debug, Clone)]
pub struct ChatEvent {
    pub chatter_user_id: String,
    pub chatter_user_login: String,
    pub message: String,
}

/// Events delivered to the application.
#[derive(Debug, Clone)]
pub enum EventSubEvent {
    ChatMessage(ChatEvent),
}

/// Parses a `notification` event payload into a typed event.
fn parse_event(subscription_type: &str, e: &serde_json::Value) -> Option<EventSubEvent> {
    match subscription_type {
        "channel.chat.message" => Some(EventSubEvent::ChatMessage(ChatEvent {
            chatter_user_id: e.get("chatter_user_id")?.as_str()?.to_string(),
            chatter_user_login: e.get("chatter_user_login")?.as_str()?.to_string(),
            message: e
                .get("message")?
                .get("text")?
                .as_str()
                .unwrap_or("")
                .to_string(),
        })),
        _ => None,
    }
}

/// A connected EventSub session.
pub struct EventSub {
    session_id: String,
    event_rx: mpsc::UnboundedReceiver<EventSubEvent>,
    connected: Arc<AtomicBool>,
}

impl EventSub {
    /// Connects to the EventSub WebSocket. Blocks until Twitch sends the
    /// `session_welcome` message (which carries the session ID). No
    /// authorization step is needed: subscriptions are created via REST and
    /// bound to the session with the session ID.
    pub async fn connect() -> Result<Self, String> {
        let (ws, _resp) = connect_async(EVENTSUB_WS_URL)
            .await
            .map_err(|e| format!("EventSub WebSocket connect failed: {e}"))?;
        let (_ws_tx, ws_rx) = ws.split();

        let (event_tx, event_rx) = mpsc::unbounded_channel::<EventSubEvent>();
        let session_id: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(None));
        let welcome = Arc::new(tokio::sync::Notify::new());
        let connected = Arc::new(AtomicBool::new(true));

        // Reader task: parses incoming messages and routes them.
        {
            let sid = Arc::clone(&session_id);
            let welcome = Arc::clone(&welcome);
            let event_tx = event_tx;
            let connected = Arc::clone(&connected);
            tokio::spawn(async move {
                let mut stream = ws_rx;
                while let Some(Ok(msg)) = stream.next().await {
                    let tokio_tungstenite::tungstenite::Message::Text(text) = msg else {
                        continue;
                    };
                    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                        continue;
                    };
                    let msg_type = v
                        .get("metadata")
                        .and_then(|m| m.get("message_type"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("");
                    match msg_type {
                        "session_welcome" => {
                            let value = v
                                .get("payload")
                                .and_then(|p| p.get("session"))
                                .and_then(|s| s.get("id"))
                                .and_then(|i| i.as_str());
                            if let Some(value) = value {
                                *sid.lock().unwrap() = Some(value.to_string());
                                welcome.notify_waiters();
                            }
                        }
                        "session_keepalive" => {}
                        "notification" => {
                            let sub_type = v
                                .get("metadata")
                                .and_then(|m| m.get("subscription_type"))
                                .and_then(|t| t.as_str())
                                .unwrap_or("");
                            if let Some(e) = v.get("payload").and_then(|p| p.get("event")) {
                                if let Some(event) = parse_event(sub_type, e) {
                                    let _ = event_tx.send(event);
                                }
                            }
                        }
                        "session_close" => {
                            tracing::info!("EventSub session closed by Twitch");
                            break;
                        }
                        _ => {}
                    }
                }
                connected.store(false, Ordering::SeqCst);
            });
        }

        let mut this = Self {
            session_id: String::new(),
            event_rx,
            connected,
        };

        // Wait for session_welcome.
        let deadline = tokio::time::Instant::now() + WELCOME_TIMEOUT;
        loop {
            if let Some(sid) = session_id.lock().unwrap().clone() {
                this.session_id = sid;
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("timeout waiting for session_welcome".into());
            }
            tokio::select! {
                _ = welcome.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }

        tracing::info!("EventSub session started (session_id={})", this.session_id);
        Ok(this)
    }

    /// The session ID, used to bind REST subscriptions to this connection.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Receives the next event, or `None` when the event channel has closed
    /// (connection lost).
    pub async fn recv_event(&mut self) -> Option<EventSubEvent> {
        self.event_rx.recv().await
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chat_event() {
        let e: serde_json::Value = serde_json::from_str(
            r#"{
                "chatter_user_id": "u-2",
                "chatter_user_login": "chatter",
                "message": {"text": "!sr bella ciao"},
                "broadcaster_user_id": "chan-1"
            }"#,
        )
        .unwrap();
        match parse_event("channel.chat.message", &e) {
            Some(EventSubEvent::ChatMessage(c)) => {
                assert_eq!(c.chatter_user_login, "chatter");
                assert_eq!(c.message, "!sr bella ciao");
            }
            other => panic!("expected ChatMessage event, got {other:?}"),
        }
    }

    #[test]
    fn ignores_unknown_event_types() {
        let e: serde_json::Value = serde_json::json!({});
        assert!(parse_event("channel.follow", &e).is_none());
    }

    #[test]
    fn chat_event_non_string_text_defaults_to_empty() {
        // `message.text` is always a string in real events, but a malformed
        // payload must not panic — a non-string text falls back to "".
        let e: serde_json::Value = serde_json::json!({
            "chatter_user_id": "u-2",
            "chatter_user_login": "chatter",
            "message": {"text": 123}
        });
        match parse_event("channel.chat.message", &e) {
            Some(EventSubEvent::ChatMessage(c)) => assert_eq!(c.message, ""),
            other => panic!("expected ChatMessage event, got {other:?}"),
        }
    }

    #[test]
    fn chat_event_missing_text_is_rejected() {
        // A payload without `message.text` is dropped (same as visema-rust).
        let e: serde_json::Value = serde_json::json!({
            "chatter_user_id": "u-2",
            "chatter_user_login": "chatter",
            "message": {}
        });
        assert!(parse_event("channel.chat.message", &e).is_none());
    }
}