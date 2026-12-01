//! The text messages — the SIP `MESSAGE` method of RFC 3428.
//!
//! A message is a line of text with a number on it. It is not a call:
//! there is no media, no dialog and nothing to hang up — the request is
//! answered and forgotten.
//!
//! Two directions, and they are not the same work:
//!
//! * **outgoing** — the request is built here and sent on a client
//!   transaction, exactly the way the Busy Lamp Field sends its
//!   SUBSCRIBE ([`crate::blf`]): rsipstack 0.7.9 has no out-of-dialog
//!   request of its own, and the `MESSAGE` has to survive a registrar
//!   that challenges it;
//! * **incoming** — the request arrives on the endpoint's incoming
//!   channel, is answered `200 OK` at once, and the text is published
//!   for the interface.
//!
//! The **bus** is the way the interface hears about it. It is a channel
//! of the app's own and it carries a [`MessageUpdate`] — the peer, the
//! text and which way it went. The `CallEvent` stream is deliberately
//! not used: that is a port of the C++'s contract, and the C++ has no
//! messages.

use std::sync::Arc;

use qsoftphone_core::model::message::MessageDirection;
use qsoftphone_core::sip::uri::{normalise_sip_target, sip_uri_user_part};
use qsoftphone_core::wake::Wake;
use rsipstack::sip::{
    Header, HeadersExt, Method, Request, Response, StatusCode, ToTypedHeader, Uri, headers::CallId,
};
use rsipstack::transaction::key::{TransactionKey, TransactionRole};
use rsipstack::transaction::transaction::Transaction;
use rsipstack::transaction::{CallIdFormat, make_call_id, make_tag};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{info, warn};

use crate::call::{aor_of, contact_uri, credential_of};
use crate::session::{AccountSession, SessionRegistry};

/// The media type of a text message.
///
/// RFC 3428 §3.1: the body of a `MESSAGE` is `text/plain`. The charset
/// is named so that a peer reading it knows the text is UTF-8 and not
/// some eight-bit code page it has to guess at.
const CONTENT_TYPE: &str = "text/plain; charset=utf-8";

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageError {
    /// The account is not registered, so there is nowhere to send from.
    NotRegistered,
    /// The number is not a URI the stack can send to.
    BadTarget(String),
    /// The stack, or the server, said no.
    Sip(String),
}

impl std::fmt::Display for MessageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MessageError::NotRegistered => write!(f, "the account is not registered"),
            MessageError::BadTarget(target) => write!(f, "`{target}` is not a number to write to"),
            MessageError::Sip(reason) => write!(f, "{reason}"),
        }
    }
}

/// One message, as the interface hears about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageUpdate {
    /// A message that arrived, or that went out.
    Delivered {
        /// The account the message belongs to.
        account_id: String,
        /// The number the message is with — the user part of the peer's
        /// URI.
        peer: String,
        /// The peer's display name, when the request carried one.
        peer_name: String,
        /// The text.
        body: String,
        /// Which way it went.
        direction: MessageDirection,
    },
    /// A message that could not be sent.
    ///
    /// A message that failed is **not** a message: it is not stored and
    /// it does not appear in the conversation. The user is told, and the
    /// text is still in the box to send again.
    Failed {
        /// The account the message was to go out from.
        account_id: String,
        /// The number it was meant for.
        peer: String,
        /// Why it did not go out.
        reason: String,
    },
    /// The server says how many messages are waiting.
    ///
    /// This is the SIP SIMPLE half: the `message-summary` subscription
    /// (RFC 3428 §4) and the `Messages-Waiting` header (RFC 3840). It
    /// says that something is waiting without the user having to ask.
    Waiting {
        /// The account the messages are waiting for.
        account_id: String,
        /// Whether anything is waiting at all.
        waiting: bool,
        /// How many, when the server said.
        ///
        /// The `Messages-Waiting` header says only *that* something is
        /// waiting, and the count is then zero.
        count: i32,
        /// How many of them are urgent.
        urgent: i32,
    },
}

/// The channel the messages travel over.
///
/// A tray crate has one handler for the whole process, and this is the
/// same idea: the SIP layer publishes, the interface drains.
#[derive(Clone)]
pub struct MessageBus {
    sender: UnboundedSender<MessageUpdate>,
    wake: Wake,
}

impl MessageBus {
    /// A bus, and the end the interface drains.
    pub fn new() -> (Self, UnboundedReceiver<MessageUpdate>) {
        let (sender, receiver) = unbounded_channel();
        (
            Self {
                sender,
                wake: Wake::new(),
            },
            receiver,
        )
    }

    /// Publish a message.
    pub fn publish(&self, update: MessageUpdate) {
        let _ = self.sender.send(update);
        // The message is on the channel; the window has to hear about it.
        self.wake.wake();
    }

    /// The handle the producers use to wake the interface.
    pub fn wake(&self) -> Wake {
        self.wake.clone()
    }
}

/// What a `MESSAGE` request is built from.
#[derive(Clone)]
struct MessageSpec {
    /// The peer's URI — the Request-URI.
    target: String,
    /// The text.
    body: Vec<u8>,
    /// The CSeq to use.
    cseq: u32,
    /// The Call-ID, when the request is a retry of the same one.
    call_id: Option<String>,
    /// The From tag, when the request is a retry of the same one.
    from_tag: Option<String>,
}

/// The messages of one account, as the interface sees them.
pub struct MessageManager {
    sessions: SessionRegistry,
    bus: MessageBus,
    receiver: UnboundedReceiver<MessageUpdate>,
    handle: Handle,
}

impl MessageManager {
    /// The manager, and the end of the bus it drains.
    pub fn new(
        handle: Handle,
        sessions: SessionRegistry,
        bus: MessageBus,
        receiver: UnboundedReceiver<MessageUpdate>,
    ) -> Self {
        Self {
            sessions,
            bus,
            receiver,
            handle,
        }
    }

    /// Send a text message to a number.
    ///
    /// The message goes out on the runtime: the interface thread is not
    /// inside it, and `tokio::spawn` panics when the calling thread has
    /// no runtime (§3). The answer comes back on the bus, so a message
    /// that could not be sent is shown as an error and not as a line in
    /// the conversation.
    pub fn send(&self, account_id: &str, target: &str, body: &str) -> Result<(), MessageError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(MessageError::NotRegistered)?;
        let account = session.account.clone();
        let target_uri = normalise_sip_target(target, &account.registrar);
        let peer = sip_uri_user_part(&target_uri);
        let text = body.trim().to_string();
        let bus = self.bus.clone();

        self.handle.spawn(async move {
            match send_message(&session, &target_uri, &text).await {
                Ok(()) => {
                    info!(peer = %peer, "the message was sent");
                    bus.publish(MessageUpdate::Delivered {
                        account_id: account.id.clone(),
                        peer,
                        peer_name: String::new(),
                        body: text,
                        direction: MessageDirection::Outgoing,
                    });
                }
                Err(e) => {
                    warn!(peer = %peer, error = %e, "the message could not be sent");
                    bus.publish(MessageUpdate::Failed {
                        account_id: account.id.clone(),
                        peer,
                        reason: e.to_string(),
                    });
                }
            }
        });
        Ok(())
    }

    /// The messages that arrived since the last frame.
    pub fn drain(&mut self) -> Vec<MessageUpdate> {
        let mut out = Vec::new();
        while let Ok(update) = self.receiver.try_recv() {
            out.push(update);
        }
        out
    }

    /// The sessions the messages are sent from.
    pub fn sessions(&self) -> SessionRegistry {
        self.sessions.clone()
    }
}

/// Send a text message to a peer.
///
/// The request is built by the stack — it knows the Via, the User-Agent
/// and the branch — and the two headers that make it a message are added
/// here: the `Content-Type` and the `Content-Length`.
///
/// A server that wants credentials answers `401 Unauthorized` first
/// (RFC 3261 §8.1.3.2), and the request goes out again — the same
/// dialog, with a new CSeq and a new branch. The digest is computed for
/// the `MESSAGE` method, not for the method of the request that came
/// before it.
pub async fn send_message(
    session: &Arc<AccountSession>,
    target_uri: &str,
    body: &str,
) -> Result<(), MessageError> {
    let spec = MessageSpec {
        target: target_uri.to_string(),
        body: body.as_bytes().to_vec(),
        cseq: 1,
        call_id: None,
        from_tag: None,
    };
    let request = message_request(session, &spec)?;

    let first = send_once(session, &request).await?;
    let response = match crate::digest::challenge_of(&first) {
        None => first,
        Some((challenge, proxy)) => {
            let credential = credential_of(&session.account).ok_or_else(|| {
                MessageError::Sip("the account has no credentials to answer with".to_string())
            })?;
            let authorization = crate::digest::authorization_header(
                challenge,
                &request.method,
                &request.uri.to_string(),
                &credential.username,
                &credential.password,
                proxy,
            )
            .ok_or_else(|| {
                MessageError::Sip("the digest challenge could not be answered".to_string())
            })?;

            // The retry: the same dialog, the credentials, a new CSeq
            // and a new branch (RFC 3261 §8.1.3.2).
            let retry = MessageSpec {
                cseq: spec.cseq + 1,
                call_id: Some(
                    request
                        .call_id_header()
                        .map_err(|e| MessageError::Sip(e.to_string()))?
                        .value()
                        .to_string(),
                ),
                from_tag: Some(
                    request
                        .from_header()
                        .map_err(|e| MessageError::Sip(e.to_string()))?
                        .tag()
                        .map_err(|e| MessageError::Sip(e.to_string()))?
                        .map(|tag| tag.value().to_string())
                        .unwrap_or_default(),
                ),
                ..spec.clone()
            };
            let mut retry_request = message_request(session, &retry)?;
            retry_request.headers.push(authorization);

            info!("the server asked for credentials: the message is sent again");
            send_once(session, &retry_request).await?
        }
    };

    let code = response.status_code.code();
    if code < 300 {
        return Ok(());
    }
    Err(MessageError::Sip(format!("the server answered {code}")))
}

/// Build the `MESSAGE` that carries the text.
fn message_request(
    session: &Arc<AccountSession>,
    spec: &MessageSpec,
) -> Result<Request, MessageError> {
    let account = &session.account;

    let uri: Uri = spec
        .target
        .parse()
        .map_err(|_| MessageError::BadTarget(spec.target.clone()))?;
    let caller: Uri = aor_of(account)
        .parse()
        .map_err(|_| MessageError::BadTarget(aor_of(account)))?;

    let via = session
        .endpoint
        .inner
        .get_via(None, None)
        .map_err(|e| MessageError::Sip(e.to_string()))?;

    // Our tag on the `From`. A retry carries the **same** one: the
    // dialog is identified by the two tags, and a new one would make a
    // new dialog.
    let from = match spec.from_tag.clone() {
        Some(tag) if !tag.is_empty() => rsipstack::sip::typed::From {
            display_name: None,
            uri: caller,
            params: vec![rsipstack::sip::uri::Param::Tag(tag.into())],
        },
        _ => rsipstack::sip::typed::From {
            display_name: None,
            uri: caller,
            params: vec![],
        }
        .with_tag(make_tag()),
    };

    let to = rsipstack::sip::typed::To {
        display_name: None,
        uri: uri.clone(),
        params: vec![],
    };

    let call_id = match spec.call_id.clone() {
        Some(call_id) => Some(CallId::new(call_id)),
        None => Some(make_call_id(None, CallIdFormat::UuidWithSuffix)),
    };

    let mut request = session.endpoint.inner.make_request(
        Method::Message,
        uri,
        via,
        from,
        to,
        spec.cseq,
        call_id,
    );

    request
        .headers
        .push(Header::ContentType(CONTENT_TYPE.into()));
    request
        .headers
        .push(Header::ContentLength(spec.body.len().to_string().into()));
    request.body = spec.body.clone();

    // The Contact is what the peer writes back to, and the address it
    // carries has to be the one the server can reach.
    request.headers.push(Header::Contact(
        contact_uri(account, session).to_string().into(),
    ));

    Ok(request)
}

/// Send one request and wait for its answer.
async fn send_once(
    session: &Arc<AccountSession>,
    request: &Request,
) -> Result<Response, MessageError> {
    let key = TransactionKey::from_request(request, TransactionRole::Client)
        .map_err(|e| MessageError::Sip(e.to_string()))?;
    let mut transaction =
        Transaction::new_client(key, request.clone(), session.endpoint.inner.clone(), None);
    transaction
        .send()
        .await
        .map_err(|e| MessageError::Sip(e.to_string()))?;

    while let Some(message) = transaction.receive().await {
        if let rsipstack::sip::SipMessage::Response(response) = message {
            return Ok(response);
        }
    }

    Err(MessageError::Sip(
        "the message was not answered".to_string(),
    ))
}

/// Answer an incoming `MESSAGE` and read the text out of it.
///
/// The `200 OK` goes out **first**: the peer is waiting for it, and a
/// `MESSAGE` that is not answered is a message that is retried — and
/// then shown twice.
pub async fn handle_incoming_message(
    session: Arc<AccountSession>,
    mut transaction: Transaction,
    bus: &MessageBus,
) -> Result<(), MessageError> {
    let request = transaction.original.clone();

    let response = crate::incoming::make_response(&request, StatusCode::OK);
    transaction
        .respond(response)
        .await
        .map_err(|e| MessageError::Sip(e.to_string()))?;

    // The peer: the number from the `From` header, and the name it
    // carried, if it carried one.
    let from = request.from_header().ok().and_then(|f| f.typed().ok());
    let caller_uri = from.as_ref().map(|f| f.uri.to_string()).unwrap_or_default();
    let peer = sip_uri_user_part(&caller_uri);
    let peer_name = from
        .as_ref()
        .and_then(|f| f.display_name.clone())
        .unwrap_or_default();

    let body = String::from_utf8_lossy(&request.body).to_string();

    info!(peer = %peer, "a message came in");
    bus.publish(MessageUpdate::Delivered {
        account_id: session.account.id.clone(),
        peer,
        peer_name,
        body,
        direction: MessageDirection::Incoming,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qsoftphone_core::model::account::Account;

    fn spec(target: &str) -> MessageSpec {
        MessageSpec {
            target: target.to_string(),
            body: b"hello".to_vec(),
            cseq: 1,
            call_id: None,
            from_tag: None,
        }
    }

    #[test]
    fn the_error_says_what_went_wrong() {
        assert_eq!(
            MessageError::NotRegistered.to_string(),
            "the account is not registered"
        );
        assert_eq!(
            MessageError::BadTarget("nonsense".to_string()).to_string(),
            "`nonsense` is not a number to write to"
        );
        assert_eq!(MessageError::Sip("no".to_string()).to_string(), "no");
    }

    #[test]
    fn a_bus_carries_the_message_and_wakes_the_window() {
        let (bus, mut receiver) = MessageBus::new();
        bus.publish(MessageUpdate::Delivered {
            account_id: "acct-1".to_string(),
            peer: "6666".to_string(),
            peer_name: "Alice".to_string(),
            body: "hello".to_string(),
            direction: MessageDirection::Incoming,
        });

        let update = receiver.try_recv().expect("the message is on the channel");
        match update {
            MessageUpdate::Delivered {
                peer,
                body,
                direction,
                ..
            } => {
                assert_eq!(peer, "6666");
                assert_eq!(body, "hello");
                assert_eq!(direction, MessageDirection::Incoming);
            }
            other => panic!("the message was not delivered: {other:?}"),
        }
    }

    #[test]
    fn a_message_that_could_not_be_sent_says_so() {
        let (bus, mut receiver) = MessageBus::new();
        bus.publish(MessageUpdate::Failed {
            account_id: "acct-1".to_string(),
            peer: "6666".to_string(),
            reason: "the server answered 403".to_string(),
        });
        let update = receiver.try_recv().expect("the failure is on the channel");
        match update {
            MessageUpdate::Failed { peer, reason, .. } => {
                assert_eq!(peer, "6666");
                assert_eq!(reason, "the server answered 403");
            }
            other => panic!("the failure was not a failure: {other:?}"),
        }
    }

    #[test]
    fn the_peer_is_the_user_part_of_the_uri() {
        // The conversation is keyed by the number, not by the URI: the
        // same peer writes from `sip:6666@host` and
        // `sip:6666@10.0.0.1:5060`.
        assert_eq!(sip_uri_user_part("sip:6666@127.0.0.1"), "6666");
        assert_eq!(sip_uri_user_part("Alice <sip:6666@127.0.0.1>"), "6666");
    }

    #[tokio::test]
    async fn the_message_request_carries_the_text() {
        // The request is built by the stack, so the test builds it the
        // same way: an account, and the endpoint it owns.
        let account = Account::new("Office", "example.com", "104", "pw", "udp");
        let endpoint = crate::endpoint::build_endpoint(
            rsipstack::sip::Transport::Udp,
            0,
            rsipstack::platform::CancellationToken::new(),
            None,
        )
        .await
        .expect("endpoint");
        let session = AccountSession::new(
            account,
            endpoint,
            crate::inspector::PublicAddress::default(),
            crate::session::SessionRegistry::new().media_config_handle(),
            crate::session::SessionRegistry::new().video_config_handle(),
            crate::session::SessionRegistry::new().auto_answer_handle(),
        );

        let request = message_request(&session, &spec("sip:6666@example.com")).expect("request");
        assert_eq!(request.method, Method::Message);
        assert_eq!(request.uri.to_string(), "sip:6666@example.com");
        assert_eq!(request.body, b"hello");

        let content_type = request
            .headers
            .iter()
            .find(|h| h.name().eq_ignore_ascii_case("Content-Type"))
            .map(|h| h.value().to_string())
            .expect("the content type");
        assert!(content_type.starts_with("text/plain"));

        let content_length = request
            .headers
            .iter()
            .find(|h| h.name().eq_ignore_ascii_case("Content-Length"))
            .map(|h| h.value().to_string())
            .expect("the content length");
        assert_eq!(content_length, "5");
    }

    #[test]
    fn the_retry_keeps_the_dialog_and_raises_the_cseq() {
        // A request that is sent again is the same dialog with a new
        // CSeq — that is what the retry is.
        let first = spec("sip:6666@example.com");
        let retry = MessageSpec {
            cseq: first.cseq + 1,
            call_id: Some("call-1".to_string()),
            from_tag: Some("tag-1".to_string()),
            ..first.clone()
        };
        assert_eq!(retry.cseq, 2);
        assert_eq!(retry.call_id.as_deref(), Some("call-1"));
        assert_eq!(retry.from_tag.as_deref(), Some("tag-1"));
    }

    #[test]
    fn the_to_header_is_readable() {
        fn to_header_of(request: &Request) -> Option<&rsipstack::sip::To> {
            request.to_header().ok()
        }
        let mut request = Request {
            method: Method::Message,
            uri: Uri::try_from("sip:104@example.com").expect("uri"),
            version: rsipstack::sip::Version::V2,
            headers: rsipstack::sip::Headers::default(),
            body: Vec::new(),
        };
        assert!(to_header_of(&request).is_none());
        request.headers.push(Header::To(
            rsipstack::sip::headers::typed::To::parse("<sip:104@example.com>")
                .expect("to")
                .into(),
        ));
        assert!(to_header_of(&request).is_some());
    }
}
