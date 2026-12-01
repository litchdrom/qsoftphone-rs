//! The text messages — the SIP `MESSAGE` method of RFC 3428.
//!
//! The test speaks real SIP over a real UDP socket, in both
//! directions:
//!
//! * a peer sends a `MESSAGE` and the app answers it `200 OK` and
//!   publishes the text;
//! * the app sends a `MESSAGE` and the peer sees it — twice, when the
//!   server asks for credentials first, which is what Asterisk does.

use std::time::Duration;

use qsoftphone_core::model::account::Account;
use qsoftphone_core::model::message::MessageDirection;
use qsoftphone_sip::endpoint::build_endpoint;
use qsoftphone_sip::incoming::serve;
use qsoftphone_sip::message::{MessageBus, MessageManager, MessageUpdate};
use qsoftphone_sip::{AccountSession, CallBus, PublicAddress, SessionRegistry};
use rsipstack::platform::CancellationToken;
use rsipstack::sip::Transport;
use rsipstack::transaction::Endpoint;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::UnboundedReceiver;

/// The `MESSAGE` a peer sends.
///
/// The `From` header is given whole — `"Alice" <sip:6666@host>` or
/// `<sip:6666@host>` — because that is how a peer writes it.
fn message_request(from: &str, body: &str) -> String {
    format!(
        "MESSAGE sip:104@example.com SIP/2.0\r\n\
         Via: SIP/2.0/UDP 10.0.0.9:5062;branch=z9hG4bK-message-1\r\n\
         Max-Forwards: 70\r\n\
         To: <sip:104@example.com>\r\n\
         From: {from};tag=message-1\r\n\
         Call-ID: message-call-1@example.com\r\n\
         CSeq: 1 MESSAGE\r\n\
         Content-Type: text/plain\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {body}",
        body.len()
    )
}

/// The value of a header in a raw SIP message.
fn header_value(message: &str, name: &str) -> Option<String> {
    message.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim().eq_ignore_ascii_case(name) {
            Some(value.trim().to_string())
        } else {
            None
        }
    })
}

/// A response to a request, mirroring the headers a transaction needs.
fn response(request: &str, status: &str, extra: &[(&str, &str)]) -> String {
    let mut out = format!("SIP/2.0 {status}\r\n");
    for name in ["Via", "From", "To", "Call-ID", "CSeq"] {
        if let Some(value) = header_value(request, name) {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    for (name, value) in extra {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("Content-Length: 0\r\n\r\n");
    out
}

/// Serve the requests that arrive on an endpoint, and hand back the
/// end of the message bus the interface drains.
fn serve_incoming(
    endpoint: &Endpoint,
    token: &CancellationToken,
) -> (MessageBus, UnboundedReceiver<MessageUpdate>) {
    let incoming = endpoint.incoming_transactions().expect("incoming channel");

    let account = Account::new("Office", "example.com", "104", "pw", "udp");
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
    let (calls, _call_events) = CallBus::new();
    let (bus, messages) = MessageBus::new();

    let served = bus.clone();
    let token = token.clone();
    tokio::spawn(async move {
        serve(incoming, token, session, calls, served).await;
    });
    (bus, messages)
}

/// Bring an endpoint up and answer whatever arrives on it.
async fn answering_endpoint() -> (rsipstack::transaction::Endpoint, u16, CancellationToken) {
    let token = CancellationToken::new();
    let endpoint = build_endpoint(Transport::Udp, 0, token.clone(), None)
        .await
        .expect("endpoint");

    let inner = endpoint.inner.clone();
    tokio::spawn(async move {
        let _ = inner.serve().await;
    });

    let port = endpoint
        .get_addrs()
        .first()
        .and_then(|addr| addr.addr.port)
        .map(|port| port.value())
        .expect("the endpoint has a local address");

    (endpoint, port, token)
}

/// The app's endpoint, its session and the manager that sends from it.
///
/// The account's registrar is the peer, so a bare number becomes a URI
/// that goes to the peer's socket.
async fn sending_app(peer_addr: std::net::SocketAddr) -> (MessageManager, CancellationToken) {
    let token = CancellationToken::new();
    let endpoint = build_endpoint(Transport::Udp, 0, token.clone(), None)
        .await
        .expect("endpoint");

    let inner = endpoint.inner.clone();
    tokio::spawn(async move {
        let _ = inner.serve().await;
    });

    let mut account = Account::new("Office", peer_addr.to_string(), "104", "secret", "udp");
    account.id = "acct-1".to_string();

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
    registry.insert("acct-1", session);

    let (bus, messages) = MessageBus::new();
    let manager = MessageManager::new(tokio::runtime::Handle::current(), registry, bus, messages);
    (manager, token)
}

#[tokio::test]
async fn an_incoming_message_is_answered_and_published() {
    let (endpoint, port, token) = answering_endpoint().await;
    let (_bus, mut messages) = serve_incoming(&endpoint, &token);

    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client socket");
    socket
        .send_to(
            message_request("\"Alice\" <sip:6666@127.0.0.1>", "hello there").as_bytes(),
            ("127.0.0.1", port),
        )
        .await
        .expect("send MESSAGE");

    let mut buf = vec![0u8; 65535];
    let (len, _) = tokio::time::timeout(Duration::from_secs(5), socket.recv_from(&mut buf))
        .await
        .expect("the MESSAGE was answered in time")
        .expect("recv");
    let answer = String::from_utf8_lossy(&buf[..len]).to_string();

    assert!(
        answer.starts_with("SIP/2.0 200 OK"),
        "a message must be answered: {answer}"
    );
    // The response mirrors the request, or the transaction on the other
    // side never matches (RFC 3261 §8.2.6).
    assert_eq!(
        header_value(&answer, "Call-ID").as_deref(),
        Some("message-call-1@example.com"),
        "{answer}"
    );
    assert_eq!(
        header_value(&answer, "CSeq").as_deref(),
        Some("1 MESSAGE"),
        "{answer}"
    );

    // And the text is published for the interface.
    let update = tokio::time::timeout(Duration::from_secs(5), messages.recv())
        .await
        .expect("the message arrived in time")
        .expect("the channel is open");
    match update {
        MessageUpdate::Delivered {
            peer,
            peer_name,
            body,
            direction,
            ..
        } => {
            assert_eq!(peer, "6666", "the conversation is keyed by the number");
            assert_eq!(peer_name, "Alice");
            assert_eq!(body, "hello there");
            assert_eq!(direction, MessageDirection::Incoming);
        }
        other => panic!("the message was not delivered: {other:?}"),
    }

    token.cancel();
}

#[tokio::test]
async fn a_message_is_sent_to_the_peer() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.expect("peer socket");
    let peer_addr = peer.local_addr().expect("peer addr");
    let (mut manager, token) = sending_app(peer_addr).await;

    manager
        .send("acct-1", "6666", "hello there")
        .expect("the message was sent");

    // The peer sees the request.
    let mut buf = vec![0u8; 65535];
    let (len, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("the MESSAGE arrived in time")
        .expect("recv");
    let request = String::from_utf8_lossy(&buf[..len]).to_string();

    assert!(
        request.starts_with(&format!("MESSAGE sip:6666@{peer_addr} ")),
        "the message must name the peer: {request}"
    );
    assert_eq!(
        header_value(&request, "Content-Type").as_deref(),
        Some("text/plain; charset=utf-8"),
        "RFC 3428 §3.1: the body is text/plain: {request}"
    );
    assert_eq!(
        header_value(&request, "Content-Length").as_deref(),
        Some("11"),
        "{request}"
    );
    assert!(
        request.ends_with("hello there"),
        "the text must be on the wire: {request}"
    );
    assert!(
        header_value(&request, "Contact").is_some(),
        "the peer has to know where to write back: {request}"
    );

    // The peer answers, and the message is reported as sent.
    let answer = response(&request, "200 OK", &[]);
    peer.send_to(answer.as_bytes(), from).await.expect("answer");

    let update = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let updates = manager.drain();
            if let Some(update) = updates.into_iter().next() {
                return update;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the message was reported in time");

    match update {
        MessageUpdate::Delivered {
            peer,
            body,
            direction,
            ..
        } => {
            assert_eq!(peer, "6666");
            assert_eq!(body, "hello there");
            assert_eq!(direction, MessageDirection::Outgoing);
        }
        other => panic!("the message was not delivered: {other:?}"),
    }

    token.cancel();
}

#[tokio::test]
async fn a_message_the_server_refuses_is_not_reported_as_sent() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.expect("peer socket");
    let peer_addr = peer.local_addr().expect("peer addr");
    let (mut manager, token) = sending_app(peer_addr).await;

    manager.send("acct-1", "6666", "hello there").expect("sent");

    let mut buf = vec![0u8; 65535];
    let (len, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("the MESSAGE arrived in time")
        .expect("recv");
    let request = String::from_utf8_lossy(&buf[..len]).to_string();

    // The server says no.
    let answer = response(&request, "403 Forbidden", &[]);
    peer.send_to(answer.as_bytes(), from).await.expect("answer");

    let update = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let updates = manager.drain();
            if let Some(update) = updates.into_iter().next() {
                return update;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the failure was reported in time");

    match update {
        MessageUpdate::Failed { peer, reason, .. } => {
            assert_eq!(peer, "6666");
            assert!(
                reason.contains("403"),
                "the reason must name the status code: {reason}"
            );
        }
        other => panic!("the message was reported as sent: {other:?}"),
    }

    token.cancel();
}

#[tokio::test]
async fn a_message_the_server_challenges_is_sent_again_with_the_digest() {
    // Asterisk asks for credentials before it will carry a MESSAGE,
    // and a MESSAGE that is not answered twice never goes out.
    let peer = UdpSocket::bind("127.0.0.1:0").await.expect("peer socket");
    let peer_addr = peer.local_addr().expect("peer addr");
    let (mut manager, token) = sending_app(peer_addr).await;

    manager.send("acct-1", "6666", "hello there").expect("sent");

    let mut buf = vec![0u8; 65535];
    let (len, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("the MESSAGE arrived in time")
        .expect("recv");
    let first = String::from_utf8_lossy(&buf[..len]).to_string();

    assert!(
        header_value(&first, "Authorization").is_none(),
        "the first request cannot carry a digest: {first}"
    );

    // The challenge.
    let challenge = response(
        &first,
        "401 Unauthorized",
        &[(
            "WWW-Authenticate",
            "Digest realm=\"asterisk\", nonce=\"abc123\", algorithm=MD5",
        )],
    );
    peer.send_to(challenge.as_bytes(), from)
        .await
        .expect("challenge");

    // The retry: the same message, with the credentials.
    let (len, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("the MESSAGE was sent again in time")
        .expect("recv");
    let second = String::from_utf8_lossy(&buf[..len]).to_string();

    let authorization =
        header_value(&second, "Authorization").expect("the retry must carry the credentials");
    assert!(
        authorization.contains("username=\"104\""),
        "the digest must be the account's: {authorization}"
    );
    assert!(
        authorization.contains("algorithm=MD5"),
        "the digest must answer the challenge: {authorization}"
    );
    assert!(
        second.contains("hello there"),
        "the retry must carry the text: {second}"
    );
    // A request that is sent again is the same dialog with a new CSeq
    // (RFC 3261 §8.1.3.2).
    assert_eq!(
        header_value(&second, "CSeq").as_deref(),
        Some("2 MESSAGE"),
        "{second}"
    );

    let answer = response(&second, "200 OK", &[]);
    peer.send_to(answer.as_bytes(), from).await.expect("answer");

    let update = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let updates = manager.drain();
            if let Some(update) = updates.into_iter().next() {
                return update;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the message was reported in time");

    match update {
        MessageUpdate::Delivered { body, .. } => assert_eq!(body, "hello there"),
        other => panic!("the message was not delivered: {other:?}"),
    }

    token.cancel();
}
