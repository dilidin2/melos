//! Port of `main/chat_message.py`.
//!
//! Thin formatting layer over a [`MessageSender`]: error messages,
//! notifications and "Now Playing" lines.

use std::sync::Arc;

use crate::twitch_handler::MessageSender;

/// Manages messages in the chat.
pub struct ChatMessage {
    sender: Arc<dyn MessageSender>,
}

impl ChatMessage {
    /// Creates a new `ChatMessage` using the given sender.
    pub fn new(sender: Arc<dyn MessageSender>) -> Self {
        Self { sender }
    }

    /// Sends an error message to a specific user: `@<username> ❌ <message>`.
    pub async fn send_error(&self, channel_id: &str, username: &str, error_message: &str) -> bool {
        let message = format!("@{username} ❌ {error_message}");
        self.sender.send_message(channel_id, &message).await
    }

    /// Sends a notification in the chat: `🎵 <message>`.
    pub async fn send_notification(&self, channel_id: &str, message: &str) -> bool {
        let formatted = format!("🎵 {message}");
        self.sender.send_message(channel_id, &formatted).await
    }

    /// Sends a "Now Playing" message.
    pub async fn send_now_playing(&self, channel_id: &str, title: &str) -> bool {
        let message = format!("🎶 Now Playing: {title}");
        self.sender.send_message(channel_id, &message).await
    }

    /// Sends a direct message (with mention): `@<username> <message>`.
    pub async fn send_direct(&self, channel_id: &str, username: &str, message: &str) -> bool {
        let formatted = format!("@{username} {message}");
        self.sender.send_message(channel_id, &formatted).await
    }

    /// Sends a public message without mention.
    pub async fn send_public(&self, channel_id: &str, message: &str) -> bool {
        self.sender.send_message(channel_id, message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::twitch_handler::MessageSender;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Records every message sent, for assertions.
    pub struct RecordingSender {
        pub messages: Mutex<Vec<(String, String)>>,
    }

    impl RecordingSender {
        pub fn new() -> Self {
            Self {
                messages: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl MessageSender for RecordingSender {
        async fn send_message(&self, channel_id: &str, message: &str) -> bool {
            self.messages
                .lock()
                .unwrap()
                .push((channel_id.to_string(), message.to_string()));
            true
        }
    }

    #[tokio::test]
    async fn error_message_prefixes_user() {
        let sender = Arc::new(RecordingSender::new());
        let cm = ChatMessage::new(sender.clone());
        cm.send_error("chan", "bob", "bad song").await;
        let msgs = sender.messages.lock().unwrap();
        assert_eq!(msgs[0].0, "chan");
        assert_eq!(msgs[0].1, "@bob ❌ bad song");
    }

    #[tokio::test]
    async fn now_playing_format() {
        let sender = Arc::new(RecordingSender::new());
        let cm = ChatMessage::new(sender.clone());
        cm.send_now_playing("chan", "Bella Ciao - @alice").await;
        let msgs = sender.messages.lock().unwrap();
        assert_eq!(msgs[0].1, "🎶 Now Playing: Bella Ciao - @alice");
    }

    #[tokio::test]
    async fn notification_format() {
        let sender = Arc::new(RecordingSender::new());
        let cm = ChatMessage::new(sender.clone());
        cm.send_notification("chan", "hello").await;
        let msgs = sender.messages.lock().unwrap();
        assert_eq!(msgs[0].1, "🎵 hello");
    }

    #[tokio::test]
    async fn direct_and_public() {
        let sender = Arc::new(RecordingSender::new());
        let cm = ChatMessage::new(sender.clone());
        cm.send_direct("chan", "bob", "hi").await;
        cm.send_public("chan", "public").await;
        let msgs = sender.messages.lock().unwrap();
        assert_eq!(msgs[0].1, "@bob hi");
        assert_eq!(msgs[1].1, "public");
    }
}
