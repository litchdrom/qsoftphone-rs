//! CRUD over the `messages` table.
//!
//! The table holds the **text messages** — the SIP `MESSAGE` method of
//! RFC 3428. A message is a line of text with a number on it, and the
//! rows are grouped by that number: one number is one conversation.

use rusqlite::{Row, params};

use crate::error::Result;
use crate::model::message::{Conversation, MessageDirection, TextMessage};
use crate::storage::db::Db;

/// CRUD over the `messages` table.
pub struct MessageStore<'a> {
    db: &'a Db,
}

impl<'a> MessageStore<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Store a message. Returns the new row id.
    pub fn insert(&self, message: &TextMessage) -> Result<i64> {
        self.db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO messages
                    (account_id, peer, peer_name, direction, body, sent_at, read)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    message.account_id,
                    message.peer,
                    message.peer_name,
                    message.direction.as_str(),
                    message.body,
                    message.sent_at,
                    message.read as i64,
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// The conversations, the newest first.
    ///
    /// One row per peer: the last message said, and how many messages
    /// have not been read. The last message is the one with the newest
    /// `sent_at` — and the newest row wins a tie, so a message that was
    /// stored late still shows up on top.
    pub fn conversations(&self) -> Result<Vec<Conversation>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT peer, peer_name, body, sent_at, unread FROM (
                     SELECT id,
                            peer,
                            peer_name,
                            body,
                            sent_at,
                            ROW_NUMBER() OVER (
                                PARTITION BY peer
                                ORDER BY sent_at DESC, id DESC
                            ) AS rank,
                            SUM(CASE WHEN direction = 'incoming' AND read = 0
                                     THEN 1 ELSE 0 END)
                                OVER (PARTITION BY peer) AS unread
                     FROM messages
                 )
                 WHERE rank = 1
                 ORDER BY sent_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], row_to_conversation)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// The messages with one peer, oldest first — the order a
    /// conversation is read in.
    pub fn with_peer(&self, peer: &str) -> Result<Vec<TextMessage>> {
        self.db.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, account_id, peer, peer_name, direction, body, sent_at, read
                 FROM messages
                 WHERE peer = ?1
                 ORDER BY sent_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![peer], row_to_message)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Mark every message with a peer as read. Returns how many rows
    /// changed.
    pub fn mark_read(&self, peer: &str) -> Result<usize> {
        self.db.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE messages SET read = 1
                 WHERE peer = ?1 AND read = 0",
                params![peer],
            )?;
            Ok(changed)
        })
    }

    /// How many messages have not been read.
    pub fn unread_count(&self) -> Result<i64> {
        self.db.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE direction = 'incoming' AND read = 0",
                [],
                |row| row.get(0),
            )?;
            Ok(count)
        })
    }
}

fn row_to_message(row: &Row<'_>) -> rusqlite::Result<TextMessage> {
    let direction: String = row.get(4)?;
    Ok(TextMessage {
        id: row.get(0)?,
        account_id: row.get(1)?,
        peer: row.get(2)?,
        peer_name: row.get(3)?,
        direction: MessageDirection::parse(&direction).unwrap_or(MessageDirection::Incoming),
        body: row.get(5)?,
        sent_at: row.get(6)?,
        read: row.get::<_, i64>(7)? != 0,
    })
}

fn row_to_conversation(row: &Row<'_>) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        peer: row.get(0)?,
        peer_name: row.get(1)?,
        last_body: row.get(2)?,
        last_at: row.get(3)?,
        unread: row.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::message::TextMessage;

    /// A store over a database that lives as long as the test does.
    fn store() -> MessageStore<'static> {
        let db: &'static crate::storage::db::Db = Box::leak(Box::new(
            crate::storage::db::Db::open_in_memory().expect("db"),
        ));
        MessageStore::new(db)
    }

    #[test]
    fn a_message_is_stored_and_read_back() {
        let store = store();
        let message = TextMessage::incoming("acct-1", "6666", "Alice", "hello", 1_000);
        let id = store.insert(&message).expect("insert");
        assert!(id > 0);

        let back = store.with_peer("6666").expect("read");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].body, "hello");
        assert_eq!(back[0].peer_name, "Alice");
        assert!(back[0].is_incoming());
        assert!(!back[0].read);
    }

    #[test]
    fn the_messages_with_a_peer_come_in_the_order_they_were_sent() {
        let store = store();
        store
            .insert(&TextMessage::outgoing("acct-1", "6666", "", "one", 100))
            .expect("insert");
        store
            .insert(&TextMessage::incoming("acct-1", "6666", "", "two", 200))
            .expect("insert");
        store
            .insert(&TextMessage::outgoing("acct-1", "6666", "", "three", 300))
            .expect("insert");

        let messages = store.with_peer("6666").expect("read");
        let bodies: Vec<&str> = messages.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["one", "two", "three"]);
    }

    #[test]
    fn a_conversation_is_one_peer() {
        let store = store();
        store
            .insert(&TextMessage::incoming(
                "acct-1", "6666", "Alice", "first", 100,
            ))
            .expect("insert");
        store
            .insert(&TextMessage::incoming(
                "acct-1", "6666", "Alice", "second", 200,
            ))
            .expect("insert");
        store
            .insert(&TextMessage::outgoing("acct-1", "7777", "Bob", "hi", 300))
            .expect("insert");

        let conversations = store.conversations().expect("read");
        assert_eq!(conversations.len(), 2);
        // The newest conversation is first.
        assert_eq!(conversations[0].peer, "7777");
        assert_eq!(conversations[1].peer, "6666");
        assert_eq!(conversations[1].last_body, "second");
    }

    #[test]
    fn the_unread_count_is_the_number_of_messages_nobody_opened() {
        let store = store();
        store
            .insert(&TextMessage::incoming("acct-1", "6666", "", "one", 100))
            .expect("insert");
        store
            .insert(&TextMessage::incoming("acct-1", "6666", "", "two", 200))
            .expect("insert");
        // What we sent is not something we have to read.
        store
            .insert(&TextMessage::outgoing("acct-1", "6666", "", "three", 300))
            .expect("insert");

        assert_eq!(store.unread_count().expect("count"), 2);
        assert_eq!(store.conversations().expect("read")[0].unread, 2);

        let changed = store.mark_read("6666").expect("mark");
        assert_eq!(changed, 2);
        assert_eq!(store.unread_count().expect("count"), 0);
    }

    #[test]
    fn a_peer_with_no_messages_has_no_conversation() {
        let store = store();
        assert!(store.conversations().expect("read").is_empty());
        assert_eq!(store.unread_count().expect("count"), 0);
    }
}
