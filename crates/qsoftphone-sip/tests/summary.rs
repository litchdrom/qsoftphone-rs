//! The message summary — the SIP SIMPLE half of the text messages.
//!
//! The test speaks real SIP over a real UDP socket:
//!
//! * the app subscribes to the `message-summary` event package, and the
//!   peer sees the request with the headers that make it a subscription;
//! * the peer sends a `NOTIFY` with the document of RFC 3428 §4.3, and
//!   the app answers it `200 OK` and publishes the count.

use std::sync::Arc;
use std::time::Duration;

use qsoftphone_core::model::account::Account;
use qsoftphone_sip::endpoint::build_endpoint;
use qsoftphone_sip::incoming::serve;
use qsoftphone_sip::message::{MessageBus, MessageUpdate};
use qsoftphone_sip::summary;
use qsoftphone_sip::{AccountSession, CallBus, PublicAddress, SessionRegistry};
use rsipstack::platform::CancellationToken;
use rsipstack::sip::Transport;
use rsipstack::transaction::Endpoint;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::UnboundedReceiver;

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

/// A response to a request, with the tag the server puts on its `To`.
///
/// The tag matters: the refresh of a subscription is an **in-dialog**
/// request, and it has to carry the tags of the dialog it belongs to.
fn response_with_tag(request: &str, status: &str, tag: &str) -> String {
    let mut out = format!("SIP/2.0 {status}\r\n");
    for name in ["Via", "From", "Call-ID", "CSeq"] {
        if let Some(value) = header_value(request, name) {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    let to = header_value(request, "To").unwrap_or_default();
    out.push_str(&format!("To: {to};tag={tag}\r\n"));
    out.push_str("Content-Length: 0\r\n\r\n");
    out
}

/// The `NOTIFY` the peer sends when the count changes.
fn notify(request: &str, peer: &str, body: &str) -> String {
    let call_id = header_value(request, "Call-ID").unwrap_or_default();
    let from = header_value(request, "From").unwrap_or_default();
    let to = header_value(request, "To").unwrap_or_default();
    format!(
        "NOTIFY sip:104@example.com SIP/2.0\r\n\
         Via: SIP/2.0/UDP {peer};branch=z9hG4bK-summary-notify\r\n\
         Max-Forwards: 70\r\n\
         From: {from}\r\n\
         To: {to};tag=server-1\r\n\
         Call-ID: {call_id}\r\n\
         CSeq: 1 NOTIFY\r\n\
         Event: message-summary\r\n\
         Subscription-State: active;expires=3600\r\n\
         Content-Type: application/simple-message-summary+xml\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {body}",
        body.len()
    )
}

/// The document of RFC 3428 §4.3.
const SUMMARY: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
    <simple-message-summary xmlns=\"urn:ietf:params:xml:ns:simple-message-summary\">\r\n\
    \x20<count>3</count>\r\n\
    \x20<urgent-count>1</urgent-count>\r\n\
    \x20<deleted-count>0</deleted-count>\r\n\
    \x20<message waiting=\"true\">sip:alice@example.com</message>\r\n\
    </simple-message-summary>";

/// Read one message from the peer.
async fn read(peer: &UdpSocket) -> (String, std::net::SocketAddr) {
    let mut buf = vec![0u8; 65535];
    let (len, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("a message arrived in time")
        .expect("recv");
    (String::from_utf8_lossy(&buf[..len]).to_string(), from)
}

/// The app: an endpoint, a session, and the router that answers what
/// arrives on it.
///
/// The account's registrar is the peer, so the subscription goes to the
/// peer's socket.
async fn app(
    peer_addr: std::net::SocketAddr,
) -> (
    Arc<AccountSession>,
    MessageBus,
    UnboundedReceiver<MessageUpdate>,
    CancellationToken,
    u16,
) {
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

    let incoming = endpoint.incoming_transactions().expect("incoming channel");
    let (calls, _call_events) = CallBus::new();
    let (bus, messages) = MessageBus::new();
    let served = bus.clone();
    let serve_token = token.clone();
    let served_session = session.clone();
    tokio::spawn(async move {
        serve(incoming, serve_token, served_session, calls, served).await;
    });

    (session, bus, messages, token, port)
}

#[tokio::test]
async fn the_subscription_asks_for_the_message_summary() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.expect("peer socket");
    let peer_addr = peer.local_addr().expect("peer addr");
    let (session, _bus, _messages, token, _port) = app(peer_addr).await;

    // The peer answers the subscription.
    let answering = tokio::spawn(async move {
        let (request, from) = read(&peer).await;
        let answer = response_with_tag(&request, "202 Accepted", "server-1");
        peer.send_to(answer.as_bytes(), from).await.expect("answer");
        request
    });

    summary::subscribe(session)
        .await
        .expect("the subscription was made");
    let request = answering.await.expect("the peer answered");

    assert!(
        request.starts_with("SUBSCRIBE sip:104@"),
        "the subscription is for our own address of record: {request}"
    );
    assert_eq!(
        header_value(&request, "Event").as_deref(),
        Some("message-summary"),
        "RFC 3428 §4: {request}"
    );
    let accept = header_value(&request, "Accept").expect("the subscription asks for a type");
    assert!(
        accept.contains("application/simple-message-summary+xml"),
        "RFC 3428 §4.3 names the type with +xml: {request}"
    );
    assert!(
        accept.contains(", application/simple-message-summary"),
        "Asterisk registers its body generator without the +xml: {request}"
    );
    assert_eq!(
        header_value(&request, "Expires").as_deref(),
        Some("3600"),
        "{request}"
    );
    assert!(
        header_value(&request, "Contact").is_some(),
        "the server has to know where to send the NOTIFYs: {request}"
    );

    token.cancel();
}

#[tokio::test]
async fn the_summary_is_read_from_the_notification() {
    let peer = UdpSocket::bind("127.0.0.1:0").await.expect("peer socket");
    let peer_addr = peer.local_addr().expect("peer addr");
    let (session, _bus, mut messages, token, _port) = app(peer_addr).await;

    // The peer answers the subscription, and then sends the summary.
    let peer_task = tokio::spawn(async move {
        let (request, from) = read(&peer).await;
        let answer = response_with_tag(&request, "202 Accepted", "server-1");
        peer.send_to(answer.as_bytes(), from).await.expect("answer");

        let peer_addr = peer.local_addr().expect("peer addr");
        let notification = notify(&request, &peer_addr.to_string(), SUMMARY);
        peer.send_to(notification.as_bytes(), from)
            .await
            .expect("notify");

        // And the answer to the NOTIFY.
        read(&peer).await.0
    });

    summary::subscribe(session)
        .await
        .expect("the subscription was made");

    let update = tokio::time::timeout(Duration::from_secs(5), messages.recv())
        .await
        .expect("the summary arrived in time")
        .expect("the channel is open");
    match update {
        MessageUpdate::Waiting {
            waiting,
            count,
            urgent,
            account_id,
        } => {
            assert!(waiting, "the server says something is waiting");
            assert_eq!(count, 3, "the count of the document");
            assert_eq!(urgent, 1, "the urgent count of the document");
            assert_eq!(account_id, "acct-1");
        }
        other => panic!("the summary was not published: {other:?}"),
    }

    let answer = peer_task.await.expect("the peer finished");
    assert!(
        answer.starts_with("SIP/2.0 200 OK"),
        "a NOTIFY that is not answered is a subscription the server gives up on: {answer}"
    );

    token.cancel();
}

#[tokio::test]
async fn a_notification_for_somebody_else_is_not_published() {
    let peer = std::sync::Arc::new(UdpSocket::bind("127.0.0.1:0").await.expect("peer socket"));
    let peer_addr = peer.local_addr().expect("peer addr");
    let (session, _bus, mut messages, token, port) = app(peer_addr).await;

    // The peer answers the subscription.
    let answering = {
        let peer = peer.clone();
        tokio::spawn(async move {
            let (request, from) = read(&peer).await;
            let answer = response_with_tag(&request, "202 Accepted", "server-1");
            peer.send_to(answer.as_bytes(), from).await.expect("answer");
        })
    };
    summary::subscribe(session)
        .await
        .expect("the subscription was made");
    answering.await.expect("the peer answered");

    // A NOTIFY on a dialog of its own: not ours, and it says nothing.
    let other = format!(
        "NOTIFY sip:104@example.com SIP/2.0\r\n\
         Via: SIP/2.0/UDP {peer_addr};branch=z9hG4bK-other\r\n\
         Max-Forwards: 70\r\n\
         From: <sip:104@example.com>;tag=other-1\r\n\
         To: <sip:104@example.com>;tag=other-2\r\n\
         Call-ID: somebody-elses-call@example.com\r\n\
         CSeq: 1 NOTIFY\r\n\
         Event: message-summary\r\n\
         Content-Type: application/simple-message-summary+xml\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {SUMMARY}",
        SUMMARY.len()
    );
    peer.send_to(other.as_bytes(), ("127.0.0.1", port))
        .await
        .expect("notify");

    // The count of somebody else is not our count.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        messages.try_recv().is_err(),
        "a summary of somebody else must not be published"
    );

    token.cancel();
}
