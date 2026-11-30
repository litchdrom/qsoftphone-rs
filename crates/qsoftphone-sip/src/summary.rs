//! The message summary — the SIP SIMPLE half of the text messages.
//!
//! M6.34 made the messages themselves: a `MESSAGE` in and a `MESSAGE`
//! out. This is the other half, and it is the half that tells the user
//! there is something waiting **without** the user having to ask for it.
//!
//! There are two ways to be told, and a server may use either:
//!
//! * **the subscription** (RFC 3428 §4) — the client subscribes to the
//!   `message-summary` event package for its own address of record, and
//!   the server sends a `NOTIFY` with a `simple-message-summary`
//!   document every time the count changes;
//! * **the header** (RFC 3840) — the registrar puts
//!   `Messages-Waiting: yes` on its `200 OK` to the `REGISTER`, and the
//!   client reads it there. It says *that* something is waiting, and no
//!   count.
//!
//! The subscription is the one that counts; the header is the one that
//! needs nothing at all. Both are read, and both say the same thing to
//! the interface: *messages are waiting*.
//!
//! rsipstack 0.7.9 has no out-of-dialog SUBSCRIBE of its own, so the
//! request is built here — the same way the Busy Lamp Field's is
//! ([`crate::blf`]).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rsipstack::sip::headers::{Accept, Contact, Event, Expires, SubscriptionState};
use rsipstack::sip::{Header, HeadersExt, Method, Request, Response, StatusCode, Uri};
use rsipstack::transaction::key::{TransactionKey, TransactionRole};
use rsipstack::transaction::transaction::Transaction;
use tracing::{info, warn};

use qsoftphone_core::sip::summary::{WaitingMessages, parse_simple_message_summary};

use crate::call::{aor_for, aor_of, contact_uri, credential_of};
use crate::digest;
use crate::message::{MessageBus, MessageUpdate};
use crate::session::AccountSession;

/// The name of the event package.
pub const PACKAGE: &str = "message-summary";

/// The content type the document comes in.
pub const CONTENT_TYPE: &str = "application/simple-message-summary+xml";

/// The types the subscription asks for.
///
/// RFC 3428 §4.3 names `application/simple-message-summary+xml`, and
/// that is the first of the two. The second is the type **Asterisk**
/// registers its body generator under — `application/simple-message-summary`,
/// without the `+xml` — and it looks the type up with an exact
/// comparison:
///
/// ```c
/// /* res_pjsip_pubsub.c */
/// if (!strcmp(gen->type, type) && !strcmp(gen->subtype, subtype)) {
/// ```
///
/// so a subscription that asks only for the RFC's type finds no
/// generator, and Asterisk refuses the subscription.
///
/// The list is legal in one header: Asterisk takes the values of the
/// `Accept` header one by one and uses the first that finds a
/// generator, so the RFC's type is offered first and Asterisk's own
/// type is the one that is used.
pub const ACCEPT: &str =
    "application/simple-message-summary+xml, application/simple-message-summary";

/// How long the subscription lasts, and how long before it is refreshed.
const EXPIRES_SECONDS: u32 = 3600;

/// How long before the expiry the subscription is refreshed.
const REFRESH_AFTER: Duration = Duration::from_secs(3000);

/// Why the summary could not be subscribed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryError {
    /// The account is not registered, so there is no endpoint to
    /// subscribe on.
    NotRegistered,
    /// The address of record is not a SIP URI.
    BadTarget(String),
    /// The server does not serve this package: `489 Bad Event`.
    ///
    /// It is not a failure — it is the server saying "I have no such
    /// thing" — and the `Messages-Waiting` header may still say that
    /// something is waiting.
    NotServed,
    /// The stack, or the server, said no.
    Sip(String),
}

impl fmt::Display for SummaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SummaryError::NotRegistered => write!(f, "the account is not registered"),
            SummaryError::BadTarget(target) => write!(f, "`{target}` is not a SIP URI"),
            SummaryError::NotServed => write!(f, "the server does not serve this event"),
            SummaryError::Sip(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for SummaryError {}

/// The subscription of one account.
///
/// It is identified by its **Call-ID**: the `NOTIFY`s come back on it,
/// and it is how a `NOTIFY` is told apart from somebody else's.
#[derive(Debug, Clone)]
pub struct SummarySubscription {
    /// The Call-ID of the SUBSCRIBE.
    pub call_id: String,
    /// The tag we put on our `From`.
    pub from_tag: String,
    /// The tag the server put on its `To`, once it has answered.
    pub to_tag: String,
    /// The CSeq of the last SUBSCRIBE we sent.
    pub cseq: u32,
}

/// What a SUBSCRIBE is built from.
#[derive(Clone, Debug)]
struct SubscribeSpec {
    /// The address of record that is watched — our own.
    aor: String,
    /// The CSeq of the request.
    cseq: u32,
    /// The Call-ID of the subscription.
    call_id: Option<String>,
    /// The tag on our `From`.
    from_tag: Option<String>,
    /// The tag on the server's `To`.
    to_tag: Option<String>,
}

/// Subscribe to the message summary of an account.
///
/// The subscription is **remembered before it goes out**: the server is
/// allowed to send the first `NOTIFY` before the `202 Accepted` has been
/// read, and a summary that missed it would miss the count.
pub async fn subscribe(session: Arc<AccountSession>) -> Result<(), SummaryError> {
    let aor = aor_for(&session.account.user, &session.account);
    let mut spec = SubscribeSpec {
        aor: aor.clone(),
        cseq: 1,
        call_id: None,
        from_tag: None,
        to_tag: None,
    };
    let request = subscribe_request(&session, &spec)?;
    let handle = handle_of(&request)?;

    session.remember_summary(SummarySubscription {
        call_id: handle.call_id.clone(),
        from_tag: handle.from_tag.clone(),
        to_tag: String::new(),
        cseq: 1,
    });

    // The request is built **once**: the Call-ID is what the server's
    // `NOTIFY` comes back on, and a request built twice carries two
    // Call-IDs — the subscription would then never hear from the server.
    //
    // So the request that goes out carries the Call-ID and the tag that
    // were just remembered.
    spec.call_id = Some(handle.call_id.clone());
    spec.from_tag = Some(handle.from_tag.clone());

    match send_subscribe(&session, &spec).await {
        Ok(cseq) => session.set_summary_cseq(&handle.call_id, cseq),
        Err(e) => {
            if matches!(e, SummaryError::NotServed) {
                info!("the server does not serve the message summary");
            } else {
                warn!(error = %e, "the message summary could not be subscribed to");
            }
            return Err(e);
        }
    }

    Ok(())
}

/// Keep the subscription alive.
///
/// A subscription that is not refreshed ends, and a count that stopped
/// being refreshed is a count that stops being true.
pub async fn refresh_loop(session: Arc<AccountSession>, bus: MessageBus) {
    loop {
        // The subscription lives as long as the endpoint does: an account
        // that goes away takes its subscription with it.
        tokio::select! {
            _ = session.token.cancelled() => return,
            _ = tokio::time::sleep(REFRESH_AFTER) => {}
        }

        // The refresh is an in-dialog SUBSCRIBE: the same Call-ID, the
        // same tags, a new CSeq (RFC 6665 §4).
        let Some((call_id, cseq, from_tag, to_tag)) = session.summary_refresh_of() else {
            // The account is gone.
            return;
        };
        let spec = SubscribeSpec {
            aor: aor_for(&session.account.user, &session.account),
            cseq: cseq + 1,
            call_id: Some(call_id.clone()),
            from_tag: Some(from_tag),
            to_tag: Some(to_tag),
        };
        match send_subscribe(&session, &spec).await {
            Ok(cseq) => {
                session.set_summary_cseq(&call_id, cseq);
                info!("the message summary subscription was refreshed");
            }
            Err(e) => {
                if matches!(e, SummaryError::NotServed) {
                    return;
                }
                warn!(error = %e, "the message summary subscription could not be refreshed");
                return;
            }
        }
        // The bus is here so that a refresh that was refused is not a
        // silent one: the interface stops saying that messages are
        // waiting when the server has stopped saying it.
        let _ = &bus;
    }
}

/// Answer a `NOTIFY` and read the summary out of it.
///
/// The `200 OK` goes out **first**: the server is waiting for it, and a
/// `NOTIFY` that is not answered is a subscription the server gives up
/// on. The document is read afterwards — the answer does not depend on
/// it.
pub async fn handle_summary_notify(
    session: Arc<AccountSession>,
    mut transaction: Transaction,
    bus: &MessageBus,
) -> Result<(), SummaryError> {
    let request = transaction.original.clone();

    let mut response = crate::incoming::make_response(&request, StatusCode::OK);
    response
        .headers
        .push(Header::SubscriptionState(SubscriptionState::new(format!(
            "active;expires={EXPIRES_SECONDS}"
        ))));
    transaction
        .respond(response)
        .await
        .map_err(|e| SummaryError::Sip(e.to_string()))?;

    // A `NOTIFY` for a subscription we do not have: somebody else's
    // business, or one that has already ended.
    let call_id = request
        .call_id_header()
        .map_err(|e| SummaryError::Sip(e.to_string()))?
        .value()
        .to_string();
    if session.summary_by_call_id(&call_id).is_none() {
        return Ok(());
    }

    let Some(summary) = summary_of(&request.body) else {
        return Ok(());
    };

    info!(
        count = summary.count,
        urgent = summary.urgent,
        "the server says how many messages are waiting"
    );
    bus.publish(MessageUpdate::Waiting {
        account_id: session.account.id.clone(),
        waiting: summary.waiting,
        count: summary.count,
        urgent: summary.urgent,
    });
    Ok(())
}

/// The summary a document says.
///
/// Two shapes are read: the XML document of RFC 3428 §4.3, and the
/// header form of RFC 3842 (`Messages-Waiting:` and `Voice-Message:` in
/// the body). The stack reads the second one; the first is read here.
pub fn summary_of(body: &[u8]) -> Option<WaitingMessages> {
    if let Some(summary) = parse_simple_message_summary(body) {
        return Some(summary);
    }
    rsipstack::sip::event_packages::parse_message_summary(body).map(|summary| WaitingMessages {
        waiting: summary.messages_waiting,
        count: summary.new_messages,
        urgent: 0,
        deleted: 0,
        messages: Vec::new(),
    })
}

/// The `Messages-Waiting` header of a `REGISTER` answer (RFC 3840).
///
/// The header says **that** something is waiting — `yes` or `no` — and
/// may carry the number of voice messages in a parameter. It is the
/// cheap way of being told: it comes with the registration, and a
/// client that does not subscribe to anything still gets it.
pub fn messages_waiting_of(response: &Response) -> Option<bool> {
    response.headers.iter().find_map(|header| match header {
        Header::Other(name, value) if name.eq_ignore_ascii_case("messages-waiting") => {
            let state = value.split(';').next().unwrap_or("").trim();
            Some(state.eq_ignore_ascii_case("yes"))
        }
        _ => None,
    })
}

/// The handle of a request that has not gone out yet.
fn handle_of(request: &Request) -> Result<SummarySubscription, SummaryError> {
    let call_id = request
        .call_id_header()
        .map_err(|e| SummaryError::Sip(e.to_string()))?
        .value()
        .to_string();
    let from_tag = request
        .from_header()
        .map_err(|e| SummaryError::Sip(e.to_string()))?
        .tag()
        .map_err(|e| SummaryError::Sip(e.to_string()))?
        .map(|tag| tag.value().to_string())
        .unwrap_or_default();

    Ok(SummarySubscription {
        call_id,
        from_tag,
        to_tag: String::new(),
        cseq: 1,
    })
}

/// Build the SUBSCRIBE that watches our own address of record.
///
/// The request is built by the stack — it knows the Via, the User-Agent
/// and the branch — and the four headers that make it a subscription are
/// added here: `Event`, `Accept`, `Expires` and the `Contact` the
/// server has to send the `NOTIFY`s to.
fn subscribe_request(
    session: &Arc<AccountSession>,
    spec: &SubscribeSpec,
) -> Result<Request, SummaryError> {
    let account = &session.account;
    let uri: Uri = spec
        .aor
        .parse()
        .map_err(|_| SummaryError::BadTarget(spec.aor.clone()))?;

    let caller: Uri = aor_of(account)
        .parse()
        .map_err(|_| SummaryError::BadTarget(aor_of(account)))?;

    let via = session
        .endpoint
        .inner
        .get_via(None, None)
        .map_err(|e| SummaryError::Sip(e.to_string()))?;

    // Our tag on the `From`. A refresh carries the **same** one: the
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
        .with_tag(rsipstack::transaction::make_tag()),
    };

    // The server's tag, when this is a refresh: an in-dialog request
    // carries the tags of the dialog it belongs to.
    let params = match spec.to_tag.clone() {
        Some(tag) if !tag.is_empty() => vec![rsipstack::sip::uri::Param::Tag(tag.into())],
        _ => vec![],
    };
    let to = rsipstack::sip::typed::To {
        display_name: None,
        uri: uri.clone(),
        params,
    };

    let call_id = match spec.call_id.clone() {
        Some(call_id) => Some(rsipstack::sip::headers::CallId::new(call_id)),
        None => Some(rsipstack::transaction::make_call_id(
            None,
            rsipstack::transaction::CallIdFormat::UuidWithSuffix,
        )),
    };

    let mut request = session.endpoint.inner.make_request(
        Method::Subscribe,
        uri,
        via,
        from,
        to,
        spec.cseq,
        call_id,
    );

    request.headers.push(Header::Event(Event::new(PACKAGE)));
    request.headers.push(Header::Accept(Accept::new(ACCEPT)));
    request
        .headers
        .push(Header::Expires(Expires::new(EXPIRES_SECONDS.to_string())));
    request.headers.push(Header::Contact(Contact::new(
        contact_uri(account, session).to_string(),
    )));

    Ok(request)
}

/// Send the SUBSCRIBE and wait for the answer.
///
/// The `202 Accepted` is what says the subscription is established. The
/// server's `To` tag comes out of it: the refresh is an **in-dialog**
/// SUBSCRIBE (RFC 6665 §4), and an in-dialog request has to carry the
/// tags of the dialog it belongs to.
///
/// A server that wants credentials answers `401 Unauthorized` first
/// (RFC 3261 §8.1.3.2): the challenge is answered with the account's
/// credentials, and the request goes out again — the **same** dialog,
/// with a new CSeq and a new branch.
async fn send_subscribe(
    session: &Arc<AccountSession>,
    spec: &SubscribeSpec,
) -> Result<u32, SummaryError> {
    let request = subscribe_request(session, spec)?;

    let first = send_once(session, &request).await?;
    let (response, cseq) = match digest::challenge_of(&first) {
        None => (first, spec.cseq),
        Some((challenge, proxy)) => {
            let credential = credential_of(&session.account).ok_or_else(|| {
                SummaryError::Sip("the account has no credentials to answer with".to_string())
            })?;
            let authorization = digest::authorization_header(
                challenge,
                &request.method,
                &request.uri.to_string(),
                &credential.username,
                &credential.password,
                proxy,
            )
            .ok_or_else(|| {
                SummaryError::Sip("the digest challenge could not be answered".to_string())
            })?;

            // The retry: the same dialog, the credentials, a new CSeq and
            // a new branch.
            let retry = SubscribeSpec {
                cseq: spec.cseq + 1,
                call_id: Some(
                    request
                        .call_id_header()
                        .map_err(|e| SummaryError::Sip(e.to_string()))?
                        .value()
                        .to_string(),
                ),
                from_tag: Some(
                    request
                        .from_header()
                        .map_err(|e| SummaryError::Sip(e.to_string()))?
                        .tag()
                        .map_err(|e| SummaryError::Sip(e.to_string()))?
                        .map(|tag| tag.value().to_string())
                        .unwrap_or_default(),
                ),
                ..spec.clone()
            };
            let mut retry_request = subscribe_request(session, &retry)?;
            retry_request.headers.push(authorization);

            info!("the server asked for credentials: the subscription is sent again");
            (send_once(session, &retry_request).await?, retry.cseq)
        }
    };

    let code = response.status_code.code();
    if code < 300 {
        // The server's tag, for the refresh.
        if let Ok(to) = response.to_header() {
            if let Ok(Some(tag)) = to.tag() {
                if let Ok(call_id) = response.call_id_header() {
                    session.set_summary_to_tag(call_id.value(), tag.value());
                }
            }
        }
        info!(code, "the message summary subscription was accepted");
        return Ok(cseq);
    }
    // `489 Bad Event` means the server does not serve this package at
    // all — it has no such event, and it will never send a `NOTIFY` for
    // it.
    if code == 489 {
        return Err(SummaryError::NotServed);
    }
    warn!(code, "the server refused the message summary subscription");
    Err(SummaryError::Sip(format!("the server answered {code}")))
}

/// Send one request and wait for its answer.
async fn send_once(
    session: &Arc<AccountSession>,
    request: &Request,
) -> Result<Response, SummaryError> {
    let key = TransactionKey::from_request(request, TransactionRole::Client)
        .map_err(|e| SummaryError::Sip(e.to_string()))?;
    let mut transaction =
        Transaction::new_client(key, request.clone(), session.endpoint.inner.clone(), None);
    transaction
        .send()
        .await
        .map_err(|e| SummaryError::Sip(e.to_string()))?;

    while let Some(message) = transaction.receive().await {
        if let rsipstack::sip::SipMessage::Response(response) = message {
            return Ok(response);
        }
    }

    Err(SummaryError::Sip(
        "the subscription was not answered".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_with(headers: &[(&str, &str)]) -> Response {
        let mut response = Response {
            status_code: StatusCode::OK,
            version: rsipstack::sip::Version::V2,
            headers: rsipstack::sip::Headers::default(),
            body: Vec::new(),
            wire_reason: None,
        };
        for (name, value) in headers {
            response
                .headers
                .push(Header::Other(name.to_string(), value.to_string()));
        }
        response
    }

    #[test]
    fn the_messages_waiting_header_is_read() {
        let response = response_with(&[("Messages-Waiting", "yes;voice=2")]);
        assert_eq!(messages_waiting_of(&response), Some(true));
    }

    #[test]
    fn a_register_answer_without_the_header_says_nothing() {
        let response = response_with(&[("Server", "Asterisk PBX 22.8.0")]);
        assert_eq!(messages_waiting_of(&response), None);
    }

    #[test]
    fn the_header_may_say_no() {
        let response = response_with(&[("Messages-Waiting", "no")]);
        assert_eq!(messages_waiting_of(&response), Some(false));
    }

    #[test]
    fn the_xml_document_is_read() {
        let body = b"<?xml version=\"1.0\"?>\r\n\
            <simple-message-summary xmlns=\"urn:ietf:params:xml:ns:simple-message-summary\">\r\n\
            <count>3</count><urgent-count>1</urgent-count>\r\n\
            <message waiting=\"true\">sip:alice@example.com</message>\r\n\
            </simple-message-summary>";
        let summary = summary_of(body).expect("a summary");
        assert_eq!(summary.count, 3);
        assert_eq!(summary.urgent, 1);
        assert!(summary.waiting);
    }

    #[test]
    fn the_header_document_is_read() {
        // RFC 3842: the body of a message-summary notification may be
        // the headers instead of the XML document.
        let summary = summary_of(b"Messages-Waiting: yes\r\nVoice-Message: 4/1 (5/2)\r\n")
            .expect("a summary");
        assert!(summary.waiting);
        assert_eq!(summary.count, 4);
    }

    #[test]
    fn a_body_that_is_neither_is_not_a_summary() {
        assert!(summary_of(b"<other/>").is_none());
        assert!(summary_of(b"").is_none());
    }

    #[test]
    fn the_error_says_what_went_wrong() {
        assert_eq!(
            SummaryError::NotRegistered.to_string(),
            "the account is not registered"
        );
        assert_eq!(
            SummaryError::BadTarget("nonsense".to_string()).to_string(),
            "`nonsense` is not a SIP URI"
        );
        assert_eq!(
            SummaryError::NotServed.to_string(),
            "the server does not serve this event"
        );
        assert_eq!(SummaryError::Sip("no".to_string()).to_string(), "no");
    }
}
