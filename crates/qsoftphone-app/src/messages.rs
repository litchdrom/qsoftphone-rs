//! The message service — the UI's side of SQLite for the text messages.
//!
//! §6: no blocking in the UI thread, ever. So the UI never touches the
//! database for the messages: it sends a command over a channel, a task
//! on the runtime does the work, and the answer comes back over another
//! channel and is drained at the top of the frame (§3).
//!
//! The SQLite call itself is blocking I/O, so it goes to tokio's
//! blocking pool rather than onto a runtime worker.
//!
//! The worker keeps **the open conversation** as its state, the way the
//! history keeps the search text: every answer carries the
//! conversations, the messages of the open conversation and the number
//! of messages nobody has read, so the interface has one state to keep
//! and not three that can disagree.

use std::sync::Arc;

use qsoftphone_core::model::message::{Conversation, TextMessage};
use qsoftphone_core::storage::Db;
use qsoftphone_core::storage::messages::MessageStore;
use qsoftphone_core::wake::Wake;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::warn;

/// What the UI asks the messages for.
enum Command {
    /// Store a message that arrived, or that went out.
    Record(TextMessage),
    /// Ask for the conversations again.
    Refresh,
    /// Open a conversation — and mark its messages as read.
    Open(String),
    /// Close the conversation that is open.
    Close,
}

/// What the messages answer with.
pub enum MessageUpdate {
    /// The state of the messages.
    State {
        /// The conversations, the newest first.
        conversations: Vec<Conversation>,
        /// The messages of the open conversation, oldest first.
        messages: Vec<TextMessage>,
        /// How many messages nobody has read.
        unread: i64,
    },
    /// The messages could not be read or written.
    Failed(String),
}

/// The messages, as the UI sees them.
pub struct MessageService {
    commands: UnboundedSender<Command>,
    updates: UnboundedReceiver<MessageUpdate>,
}

impl MessageService {
    /// Start the message worker on the runtime.
    pub fn new(handle: Handle, db: Arc<Db>, wake: Wake) -> Self {
        let (commands, inbox) = unbounded_channel();
        let (outbox, updates) = unbounded_channel();
        handle.spawn(async move {
            worker(db, inbox, outbox, wake).await;
        });
        Self { commands, updates }
    }

    /// Store a message. The write happens on the runtime.
    pub fn record(&self, message: TextMessage) {
        let _ = self.commands.send(Command::Record(message));
    }

    /// Ask for the state again.
    pub fn refresh(&self) {
        let _ = self.commands.send(Command::Refresh);
    }

    /// Open a conversation, and mark its messages as read.
    pub fn open(&self, peer: &str) {
        let _ = self.commands.send(Command::Open(peer.to_string()));
    }

    /// Close the conversation that is open.
    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }

    /// The answers that arrived since the last frame.
    pub fn drain(&mut self) -> Vec<MessageUpdate> {
        let mut out = Vec::new();
        while let Ok(update) = self.updates.try_recv() {
            out.push(update);
        }
        out
    }
}

/// The worker: every command is answered with the whole state, so a
/// message that comes in shows up without the UI asking again.
async fn worker(
    db: Arc<Db>,
    mut inbox: UnboundedReceiver<Command>,
    outbox: UnboundedSender<MessageUpdate>,
    wake: Wake,
) {
    let mut open: Option<String> = None;

    while let Some(command) = inbox.recv().await {
        let stored = match command {
            Command::Record(message) => Some(message),
            Command::Refresh => None,
            Command::Open(peer) => {
                open = Some(peer);
                None
            }
            Command::Close => {
                open = None;
                None
            }
        };

        let db = db.clone();
        let peer = open.clone();

        // SQLite is blocking I/O: the blocking pool, not a runtime
        // worker.
        let outcome = tokio::task::spawn_blocking(move || {
            let store = MessageStore::new(&db);
            if let Some(message) = stored {
                store.insert(&message)?;
            }
            let conversations = store.conversations()?;
            let messages = match peer.as_deref() {
                Some(peer) => {
                    store.mark_read(peer)?;
                    store.with_peer(peer)?
                }
                None => Vec::new(),
            };
            let unread = store.unread_count()?;
            Ok::<_, qsoftphone_core::error::Error>((conversations, messages, unread))
        })
        .await;

        match outcome {
            Ok(Ok((conversations, messages, unread))) => {
                let _ = outbox.send(MessageUpdate::State {
                    conversations,
                    messages,
                    unread,
                });
            }
            Ok(Err(e)) => {
                warn!(error = %e, "the messages could not be read");
                let _ = outbox.send(MessageUpdate::Failed(e.to_string()));
            }
            Err(e) => {
                warn!(error = %e, "the message task failed");
                let _ = outbox.send(MessageUpdate::Failed(e.to_string()));
            }
        }
        // The state is on the channel; the window has to hear about it.
        wake.wake();
    }
}
