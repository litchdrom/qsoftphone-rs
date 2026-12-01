//! The forwarding rule: a call that goes somewhere else by itself.
//!
//! The test speaks real SIP over a real UDP socket: it sends an INVITE
//! the way a PBX sends one, and it looks at what comes back. The rule
//! is the account's own — a number, and a delay — and the answer is a
//! `302 Moved Temporarily` (RFC 3261 §21.4): the caller is told to try
//! the target instead, and the call is never answered.

use std::time::Duration;

use qsoftphone_core::model::account::Account;
use qsoftphone_core::model::call_event::CallEventType;
use qsoftphone_sip::endpoint::build_endpoint;
use qsoftphone_sip::incoming::serve;
use qsoftphone_sip::{AccountSession, CallBus, MessageBus, PublicAddress, SessionRegistry};
use rsipstack::platform::CancellationToken;
use rsipstack::sip::Transport;
use rsipstack::transaction::Endpoint;
use tokio::net::UdpSocket;

/// The offer a PBX sends.
const OFFER: &str = concat!(
    "v=0\r\n",
    "o=asterisk 1 1 IN IP4 127.0.0.1\r\n",
    "s=Asterisk PBX\r\n",
    "c=IN IP4 127.0.0.1\r\n",
    "t=0 0\r\n",
    "m=audio 40000 RTP/AVP 0 8\r\n",
    "a=rtpmap:0 PCMU/8000\r\n",
    "a=rtpmap:8 PCMA/8000\r\n",
    "a=ptime:20\r\n",
);

/// An INVITE, the way a PBX sends one.
fn invite(tag: &str) -> String {
    format!(
        "INVITE sip:104@example.com SIP/2.0\r\n\
         Via: SIP/2.0/UDP 10.0.0.9:5062;branch=z9hG4bK-{tag}\r\n\
         Max-Forwards: 70\r\n\
         To: <sip:104@example.com>\r\n\
         From: <sip:asterisk@example.com>;tag={tag}\r\n\
         Call-ID: {tag}@example.com\r\n\
         CSeq: 1 INVITE\r\n\
         Contact: <sip:asterisk@10.0.0.9:5062>\r\n\
         Content-Type: application/sdp\r\n\
         Content-Length: {length}\r\n\
         \r\n\
         {body}",
        length = OFFER.len(),
        body = OFFER,
    )
}

/// The responses that come back, until the deadline.
async fn responses(socket: &UdpSocket, within: Duration) -> Vec<String> {
    let mut buf = vec![0u8; 65535];
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok(Ok((len, _))) = tokio::time::timeout(left, socket.recv_from(&mut buf)).await else {
            break;
        };
        seen.push(String::from_utf8_lossy(&buf[..len]).to_string());
    }
    seen
}

/// Whether one of the responses is this status.
fn has(seen: &[String], status: &str) -> bool {
    seen.iter().any(|message| message.starts_with(status))
}

/// Bring an endpoint up, for an account that forwards as asked.
///
/// `target` is the number the calls go to, and `delay` is how long they
/// ring for the user first. An empty target is an account with no rule.
async fn forwarding_endpoint(
    target: &str,
    delay: u32,
) -> (
    rsipstack::transaction::Endpoint,
    u16,
    CancellationToken,
    tokio::sync::mpsc::UnboundedReceiver<qsoftphone_sip::CallUpdate>,
) {
    let token = CancellationToken::new();
    let endpoint = build_endpoint(Transport::Udp, 0, token.clone(), None)
        .await
        .expect("endpoint");

    let inner = endpoint.inner.clone();
    tokio::spawn(async move {
        let _ = inner.serve().await;
    });

    let incoming = endpoint.incoming_transactions().expect("incoming channel");
    let mut account = Account::new("Office", "example.com", "104", "pw", "udp");
    // The rule is the account's own, and it comes with the account.
    account.forward_to = target.to_string();
    account.forward_delay_sec = delay;
    let registry = SessionRegistry::new();
    let session = AccountSession::new(
        account,
        Endpoint {
            inner: endpoint.inner.clone(),
        },
        PublicAddress::default(),
        registry.media_config_handle(),
        registry.video_config_handle(),
        registry.auto_answer_handle(),
    );
    let (bus, updates) = CallBus::new();
    let (messages, _message_events) = MessageBus::new();

    let serve_token = token.clone();
    tokio::spawn(async move {
        serve(incoming, serve_token, session, bus, messages).await;
    });

    let port = endpoint
        .get_addrs()
        .first()
        .and_then(|addr| addr.addr.port)
        .map(|port| port.value())
        .expect("the endpoint has a local address");

    (endpoint, port, token, updates)
}

/// The call's end, as the interface would see it.
async fn the_end(
    updates: &mut tokio::sync::mpsc::UnboundedReceiver<qsoftphone_sip::CallUpdate>,
    within: Duration,
) -> Option<qsoftphone_sip::CallUpdate> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, updates.recv()).await {
            Ok(Some(update)) => {
                if update.event.event_type == CallEventType::CallEnded {
                    return Some(update);
                }
            }
            Ok(None) => return None,
            Err(_) => return None,
        }
    }
}

#[tokio::test]
async fn a_call_the_account_forwards_at_once_is_moved_on() {
    // The rule: everything that comes in goes to 200, at once.
    let (_endpoint, port, token, mut updates) = forwarding_endpoint("200", 0).await;

    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client socket");
    socket
        .send_to(invite("fwd-1").as_bytes(), ("127.0.0.1", port))
        .await
        .expect("send INVITE");

    let seen = responses(&socket, Duration::from_secs(5)).await;

    assert!(
        has(&seen, "SIP/2.0 180 Ringing"),
        "the call must ring before it is moved on:\n{seen:#?}"
    );
    assert!(
        has(&seen, "SIP/2.0 302 Moved Temporarily"),
        "the call must be moved on:\n{seen:#?}"
    );
    assert!(
        !has(&seen, "SIP/2.0 200 OK"),
        "a forwarded call must never be answered:\n{seen:#?}"
    );

    // The `302` carries where to try next (RFC 3261 §21.4): the bare
    // number is made into a URI at the account's own registrar, so the
    // call lands in the realm it came in on.
    let moved = seen
        .iter()
        .find(|message| message.starts_with("SIP/2.0 302"))
        .expect("the move");
    assert!(
        moved.contains("sip:200@example.com"),
        "the move does not say where to try:\n{moved}"
    );

    // And the call is over: the app is not in it any more, it moved it
    // on — and a call that is over is a call that is in the history.
    let ended = the_end(&mut updates, Duration::from_secs(5)).await;
    let ended = ended.expect("the forwarded call never ended");
    assert_eq!(ended.event.sip_code, 302);
    assert_eq!(ended.event.call_id, "fwd-1@example.com");

    token.cancel();
}

#[tokio::test]
async fn an_account_with_no_rule_keeps_the_call_ringing() {
    // No rule: the call is the user's, and it keeps ringing.
    let (_endpoint, port, token, _updates) = forwarding_endpoint("", 0).await;

    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client socket");
    socket
        .send_to(invite("fwd-2").as_bytes(), ("127.0.0.1", port))
        .await
        .expect("send INVITE");

    let seen = responses(&socket, Duration::from_secs(3)).await;

    assert!(
        has(&seen, "SIP/2.0 180 Ringing"),
        "the call must ring:\n{seen:#?}"
    );
    assert!(
        !has(&seen, "SIP/2.0 302 Moved Temporarily"),
        "a call with no rule must not be moved on:\n{seen:#?}"
    );

    token.cancel();
}

#[tokio::test]
async fn a_rule_with_a_delay_lets_the_call_ring_first() {
    // The rule waits: the call rings for the user for a second, and only
    // then goes on. A rule that moved the call on at once would take the
    // call away from the user before they heard it.
    let (_endpoint, port, token, _updates) = forwarding_endpoint("200", 1).await;

    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client socket");
    socket
        .send_to(invite("fwd-3").as_bytes(), ("127.0.0.1", port))
        .await
        .expect("send INVITE");

    // Half a second in, the call is still the user's.
    let early = responses(&socket, Duration::from_millis(500)).await;
    assert!(
        has(&early, "SIP/2.0 180 Ringing"),
        "the call must ring first:\n{early:#?}"
    );
    assert!(
        !has(&early, "SIP/2.0 302 Moved Temporarily"),
        "the call must not be moved on before the delay is up:\n{early:#?}"
    );

    // And after it, it goes on.
    let late = responses(&socket, Duration::from_secs(5)).await;
    assert!(
        has(&late, "SIP/2.0 302 Moved Temporarily"),
        "the call must be moved on after the delay:\n{late:#?}"
    );

    token.cancel();
}
