//! The text messages — the SIP `MESSAGE` method of RFC 3428.
//!
//! A message is a **line of text** and not a call: it has no media, no
//! dialog and no duration. It is kept here, next to the call history,
//! because that is what the user sees — a conversation with a number.
//!
//! The conversation is the unit the interface works in: the messages are
//! grouped by the **peer** they are with, and the peer is what the user
//! recognises. A number is the peer; a display name, when the server sent
//! one, is kept beside it.

use serde::{Deserialize, Serialize};

/// Which way the message was going.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageDirection {
    /// The peer sent it.
    #[default]
    Incoming,
    /// We sent it.
    Outgoing,
}

impl MessageDirection {
    /// The name the row carries.
    pub fn as_str(self) -> &'static str {
        match self {
            MessageDirection::Incoming => "incoming",
            MessageDirection::Outgoing => "outgoing",
        }
    }

    /// The name a row carries, read back.
    ///
    /// An unknown name is **incoming**: a row that cannot be read is
    /// better shown as something that arrived than as something we sent.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "incoming" => Some(MessageDirection::Incoming),
            "outgoing" => Some(MessageDirection::Outgoing),
            _ => None,
        }
    }
}

/// One text message.
///
/// The serialised names mirror the `messages` table columns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMessage {
    /// Row id; zero before the row has been inserted.
    pub id: i64,
    /// The account the message belongs to — the account's UUID.
    pub account_id: String,
    /// The number the message is with — the **user part** of the peer's
    /// URI. This is what groups the conversation.
    pub peer: String,
    /// The peer's display name, when there was one.
    pub peer_name: String,
    /// Which way it went.
    pub direction: MessageDirection,
    /// The text itself.
    pub body: String,
    /// Epoch milliseconds.
    pub sent_at: i64,
    /// Whether the user has seen it.
    pub read: bool,
}

impl TextMessage {
    /// A message that has just arrived.
    pub fn incoming(
        account_id: &str,
        peer: &str,
        peer_name: &str,
        body: &str,
        sent_at: i64,
    ) -> Self {
        Self {
            id: 0,
            account_id: account_id.to_string(),
            peer: peer.to_string(),
            peer_name: peer_name.to_string(),
            direction: MessageDirection::Incoming,
            body: body.to_string(),
            sent_at,
            read: false,
        }
    }

    /// A message that has just gone out.
    pub fn outgoing(
        account_id: &str,
        peer: &str,
        peer_name: &str,
        body: &str,
        sent_at: i64,
    ) -> Self {
        Self {
            id: 0,
            account_id: account_id.to_string(),
            peer: peer.to_string(),
            peer_name: peer_name.to_string(),
            direction: MessageDirection::Outgoing,
            body: body.to_string(),
            sent_at,
            read: true,
        }
    }

    /// Whether the message is from the peer.
    pub fn is_incoming(&self) -> bool {
        self.direction == MessageDirection::Incoming
    }
}

/// One conversation — the messages with one peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    /// The number the conversation is with.
    pub peer: String,
    /// The peer's display name, when there was one.
    pub peer_name: String,
    /// The text of the last message — the line under the name.
    pub last_body: String,
    /// When the last message was, in epoch milliseconds.
    pub last_at: i64,
    /// How many messages have not been read.
    pub unread: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_direction_names_are_stable() {
        assert_eq!(MessageDirection::Incoming.as_str(), "incoming");
        assert_eq!(MessageDirection::Outgoing.as_str(), "outgoing");
        assert_eq!(
            MessageDirection::parse("outgoing"),
            Some(MessageDirection::Outgoing)
        );
        assert_eq!(MessageDirection::parse("nonsense"), None);
    }

    #[test]
    fn an_incoming_message_is_not_read_yet() {
        let message = TextMessage::incoming("acct-1", "6666", "Alice", "hello", 42);
        assert!(message.is_incoming());
        assert!(!message.read, "a message nobody opened is unread");
        assert_eq!(message.peer, "6666");
    }

    #[test]
    fn a_message_we_sent_is_read() {
        let message = TextMessage::outgoing("acct-1", "6666", "Alice", "hi", 42);
        assert!(!message.is_incoming());
        assert!(message.read, "we know what we sent");
    }
}
