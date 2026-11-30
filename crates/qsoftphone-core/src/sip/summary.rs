//! The message summary — what the server says is waiting.
//!
//! Two documents say the same thing, and a server may use either:
//!
//! * **RFC 3428 §4.3** — the `simple-message-summary` XML document, which
//!   is what a `message-summary` subscription is served with. It counts
//!   the messages and lists them.
//! * **RFC 3842** — the `Messages-Waiting` and `Voice-Message` headers
//!   in the body of a `message-summary` notification. It says whether
//!   anything is waiting, and how much of it is voice.
//!
//! Everything here is a pure function over strings — the documents are
//! parsed, and the summary is worked out from them. §6.

/// What the server says is waiting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WaitingMessages {
    /// Whether anything is waiting at all.
    ///
    /// The count says it, but a server that says "yes" and then gives a
    /// count of zero is still saying something: the messages are there and
    /// they have been read.
    pub waiting: bool,
    /// How many messages are waiting.
    pub count: i32,
    /// How many of them are urgent.
    pub urgent: i32,
    /// How many have been deleted since the last summary.
    pub deleted: i32,
    /// The messages themselves — the address of each one.
    pub messages: Vec<String>,
}

impl WaitingMessages {
    /// Nothing is waiting.
    pub fn none() -> Self {
        Self::default()
    }

    /// A summary that says only *that* something is waiting.
    ///
    /// This is what RFC 3840's `Messages-Waiting: yes` gives: the fact,
    /// and no count.
    pub fn waiting_only() -> Self {
        Self {
            waiting: true,
            ..Self::default()
        }
    }

    /// The number the user is told.
    ///
    /// A summary with a count says the count; a summary that only says
    /// *waiting* has no number to give.
    pub fn count_or_none(&self) -> Option<i32> {
        if self.count > 0 {
            Some(self.count)
        } else {
            None
        }
    }
}

/// Read the `simple-message-summary` document of RFC 3428 §4.3.
///
/// The document looks like this:
///
/// ```xml
/// <?xml version="1.0" encoding="UTF-8"?>
/// <simple-message-summary xmlns="urn:ietf:params:xml:ns:simple-message-summary">
///   <count>2</count>
///   <urgent-count>0</urgent-count>
///   <deleted-count>0</deleted-count>
///   <message waiting="true">sip:alice@example.com</message>
/// </simple-message-summary>
/// ```
///
/// The document is read **by hand**: a namespace is not a name, and the
/// tags that matter are the ones the RFC names. A document that is not a
/// summary at all is `None` — the caller then tries the other shape.
pub fn parse_simple_message_summary(body: &[u8]) -> Option<WaitingMessages> {
    let text = std::str::from_utf8(body).ok()?;

    let count = number_in(text, "count");
    let urgent = number_in(text, "urgent-count");
    let deleted = number_in(text, "deleted-count");
    let messages = messages_in(text);

    // A document that says nothing at all is not a summary.
    if count.is_none() && urgent.is_none() && deleted.is_none() && messages.is_empty() {
        return None;
    }

    let count = count.unwrap_or(messages.len() as i32);
    let urgent = urgent.unwrap_or(0);
    let deleted = deleted.unwrap_or(0);

    Some(WaitingMessages {
        waiting: count > 0 || urgent > 0,
        count,
        urgent,
        deleted,
        messages,
    })
}

/// The number inside an element.
///
/// The element has to be an element of its own: `<count>` is the count,
/// and `<urgent-count>` is not — the tag is read to its end, so the
/// urgent count cannot be mistaken for the count.
fn number_in(text: &str, name: &str) -> Option<i32> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    text[start..end].trim().parse().ok()
}

/// The addresses of the messages in the document.
///
/// A `<message>` element may carry attributes — `waiting="true"` is the
/// one the RFC uses — so the tag is read to its `>` and the text after it
/// is the address.
fn messages_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<message") {
        let tag_end = match rest[start..].find('>') {
            Some(end) => start + end + 1,
            None => break,
        };
        let body_start = tag_end;
        let end = match rest[body_start..].find("</message>") {
            Some(end) => body_start + end,
            None => break,
        };
        let address = rest[body_start..end].trim();
        if !address.is_empty() {
            out.push(address.to_string());
        }
        rest = &rest[end + "</message>".len()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n\
        <simple-message-summary xmlns=\"urn:ietf:params:xml:ns:simple-message-summary\">\r\n\
        \x20 <count>2</count>\r\n\
        \x20 <urgent-count>1</urgent-count>\r\n\
        \x20 <deleted-count>3</deleted-count>\r\n\
        \x20 <message waiting=\"true\">sip:alice@example.com</message>\r\n\
        \x20 <message>sip:bob@example.com</message>\r\n\
        </simple-message-summary>\r\n";

    #[test]
    fn the_document_is_read() {
        let summary = parse_simple_message_summary(DOCUMENT.as_bytes()).expect("a summary");
        assert_eq!(summary.count, 2);
        assert_eq!(summary.urgent, 1);
        assert_eq!(summary.deleted, 3);
        assert!(summary.waiting);
        assert_eq!(summary.messages.len(), 2);
        assert_eq!(summary.messages[0], "sip:alice@example.com");
        assert_eq!(summary.messages[1], "sip:bob@example.com");
    }

    #[test]
    fn the_urgent_count_is_not_the_count() {
        // `<urgent-count>` ends with the name of the count, so a reader
        // that only looks for "count" would read the wrong number.
        let summary =
            parse_simple_message_summary(b"<count>0</count><urgent-count>4</urgent-count>")
                .expect("a summary");
        assert_eq!(summary.count, 0);
        assert_eq!(summary.urgent, 4);
        assert!(summary.waiting);
    }

    #[test]
    fn a_document_with_no_count_is_counted_from_the_messages() {
        let summary = parse_simple_message_summary(
            b"<simple-message-summary><message>sip:a@x</message><message>sip:b@x</message></simple-message-summary>",
        )
        .expect("a summary");
        assert_eq!(summary.count, 2);
        assert_eq!(summary.messages.len(), 2);
    }

    #[test]
    fn a_document_with_nothing_in_it_is_not_a_summary() {
        assert!(parse_simple_message_summary(b"<other/>").is_none());
        assert!(parse_simple_message_summary(b"").is_none());
        assert!(parse_simple_message_summary(&[0xff, 0xfe]).is_none());
    }

    #[test]
    fn an_empty_summary_says_nothing_is_waiting() {
        let summary = parse_simple_message_summary(b"<count>0</count>").expect("a summary");
        assert_eq!(summary.count, 0);
        assert!(!summary.waiting);
        assert_eq!(summary.count_or_none(), None);
    }

    #[test]
    fn the_waiting_only_summary_has_no_number() {
        let summary = WaitingMessages::waiting_only();
        assert!(summary.waiting);
        assert_eq!(summary.count_or_none(), None);
        assert!(WaitingMessages::none().count_or_none().is_none());
    }
}
