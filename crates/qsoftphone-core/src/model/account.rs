//! Accounts: the stored configuration and the per-account policy the
//! call core needs.
//!
//! Port of the C++ `AccountProfile`
//! (`src/core/call/AccountProfile.h`). The SIP layer knows about
//! transports, dialogs and codecs. It does *not* know which headers
//! the user considers meaningful — that is per-account policy, so it
//! lives here and is handed to the core as a plain value.

use serde::{Deserialize, Serialize};

use crate::model::status::DEFAULT_STATUS_ID;

/// A captured SIP header set: header name to value.
///
/// A `BTreeMap` rather than a `HashMap` so that iteration order is
/// deterministic — the set is serialised into events and webhooks,
/// and stable ordering keeps those payloads diffable.
pub type HeaderMap = std::collections::BTreeMap<String, String>;

/// One watched extension, and the number that is dialled for it.
///
/// A Busy Lamp Field watches an **extension**, but the number that
/// reaches it is not always the extension. On many dialplans the
/// extension `101` is reached at `00101`, or through a queue at `200`,
/// or through a feature code at `*300` — and dialling `101` itself
/// rings nothing.
///
/// So the two are separate: `watch` is who the lamp is **about**, and
/// `dial` is what pressing the lamp **does**.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlfEntry {
    /// The extension whose state is watched.
    pub watch: String,
    /// The number that is dialled when the lamp is pressed.
    ///
    /// Empty = the watched extension itself.
    pub dial: String,
}

impl BlfEntry {
    /// The number to dial.
    ///
    /// An empty `dial` means "the extension itself" — which is the
    /// ordinary case, and the one a user does not have to think about.
    pub fn dial_target(&self) -> &str {
        let dial = self.dial.trim();
        if dial.is_empty() {
            self.watch.trim()
        } else {
            dial
        }
    }
}

/// A SIP account as it is stored in SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Account {
    /// UUID; assigned on creation.
    pub id: String,
    /// Human label, e.g. "Office".
    pub label: String,
    /// The registrar, e.g. `sip:example.com` or `example.com:5060`.
    pub registrar: String,
    /// SIP user part, e.g. "104".
    pub user: String,
    /// SIP password. Never serialised — see [`Account::public_view`].
    #[serde(skip_serializing)]
    pub password: String,
    /// `udp`, `tcp` or `tls`.
    pub transport: String,
    /// Optional SIP domain, when it differs from the registrar.
    pub domain: String,
    /// Optional outbound proxy.
    pub outbound_proxy: String,
    /// Header that carries the caller's display name.
    pub caller_id_header: String,
    /// Header that carries the number the remote party dialled.
    pub dialed_number_header: String,
    /// Allowlist of extra headers that may leave the core.
    pub capture_headers: Vec<String>,
    /// The extra headers this account puts on its **outgoing** calls.
    ///
    /// A PBX often wants something on the INVITE that the SIP headers
    /// do not carry — a ticket number, a CRM id, the queue the call is
    /// for. Every account has its own list: `X-var1=…`, `X-var2=…`.
    ///
    /// The value may be a **template**: `$callerid`, `$called`, `$user`
    /// and `$account` are replaced with what the call has at the
    /// moment it goes out.
    ///
    /// A header whose name is not a legal header name (RFC 3261 §20) is
    /// dropped on the way out — a message with a broken header in it is
    /// a message the peer may refuse.
    pub custom_headers: Vec<(String, String)>,
    /// The extensions whose Busy Lamp Field this account watches.
    ///
    /// The lamps are the little lights that say whether a colleague is
    /// free, busy or ringing (RFC 3903). They are per-account: the
    /// extension is on the server **this** account is registered with,
    /// and the same number on another server is a different person.
    ///
    /// Each entry has **two** values: the extension to watch, and the
    /// number to dial for it — which is often not the same one.
    ///
    /// Empty = no lamps. An account that watches nothing sends no
    /// subscriptions at all.
    pub blf_extensions: Vec<BlfEntry>,
    /// The prefix that turns a **ringing** lamp into a pickup.
    ///
    /// When a watched extension starts ringing, the app dials this
    /// prefix and the extension — `**` and `104` make `**104` — and the
    /// PBX hands the call over instead of letting it ring at a desk
    /// that cannot answer it. It is the way a Yealink does it.
    ///
    /// It is per-account, because the prefix is a **feature code of the
    /// server** this account is registered with: `**` on one PBX means
    /// nothing on another.
    ///
    /// Empty = the pickup is off. A softphone that answers other
    /// people's calls on its own is a softphone nobody leaves running.
    pub blf_pickup_prefix: String,
    /// Which CRM plugin handles this account. Empty = local contacts.
    pub crm_preset_id: String,
    /// The WAV file this account rings with.
    ///
    /// Empty = the app's own ringtone (the `audio.ringtoneFile` in the
    /// settings file). A path here is this account's own sound, so two
    /// accounts can be told apart by the ring that sounds for them —
    /// which is the whole point of having a per-account ringtone.
    pub ringtone_file: String,
    /// The status this account shows.
    ///
    /// The **id** of a status — `ready`, `online`, `pause`, or one of
    /// the user's own. The statuses themselves are the user's, and
    /// they live in the settings file
    /// ([`crate::config::AppConfig::statuses`]): a state of the user
    /// is a state of the user, not a state of one account.
    ///
    /// What the status *does* belongs to the status and not to the
    /// account — see
    /// [`crate::model::status::StatusDefinition`].
    pub status: String,
    /// The number the calls of this account are forwarded to. Empty =
    /// no forwarding.
    ///
    /// The rule is **per account** and not per user: the account on
    /// the night desk sends everything to a mobile, and the office
    /// account does not. It is a plain number — the same string the
    /// dialer would dial — so a rule that points at a short code and
    /// one that points at a full number are written by the same code.
    pub forward_to: String,
    /// How long a call rings before it is forwarded. 0 = at once.
    ///
    /// Zero is the unconditional case: the call is forwarded the
    /// moment it arrives and the user never hears it. A delay of N is
    /// the *no answer → forward* case: the call rings for the user
    /// for N seconds and goes on its own way if nobody picks it up.
    pub forward_delay_sec: u32,
    /// Epoch milliseconds.
    pub created_at: i64,
    /// Epoch milliseconds.
    pub updated_at: i64,
}

impl Account {
    /// A new account with a generated id.
    pub fn new(
        label: impl Into<String>,
        registrar: impl Into<String>,
        user: impl Into<String>,
        password: impl Into<String>,
        transport: impl Into<String>,
    ) -> Self {
        let now = now_ms();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            label: label.into(),
            registrar: registrar.into(),
            user: user.into(),
            password: password.into(),
            transport: transport.into(),
            // A new account is ready: it is the state a phone is in
            // when nobody has said otherwise.
            status: DEFAULT_STATUS_ID.to_string(),
            created_at: now,
            updated_at: now,
            ..Default::default()
        }
    }

    /// The per-account policy the call core consumes.
    pub fn profile(&self) -> AccountProfile {
        AccountProfile {
            id: self.id.clone(),
            label: self.label.clone(),
            user: self.user.clone(),
            caller_id_header: self.caller_id_header.clone(),
            dialed_number_header: self.dialed_number_header.clone(),
            capture_headers: self.capture_headers.clone(),
            crm_preset_id: self.crm_preset_id.clone(),
        }
    }

    /// The account without the password, safe to log or serialise.
    pub fn public_view(&self) -> Account {
        let mut view = self.clone();
        view.password.clear();
        view
    }

    /// The number that picks up a call that is ringing on an extension.
    ///
    /// The prefix and the extension, with nothing between them: `**` and
    /// `104` make `**104`, which is what the PBX reads as *pick up the
    /// call that is ringing on 104*.
    ///
    /// `None` when the account has no pickup prefix — the feature is
    /// off — or when there is no extension to pick up. The extension
    /// that is picked up is the **watched** one: the lamp is about that
    /// extension, and the number that reaches the extension may be a
    /// different one altogether.
    pub fn pickup_target(&self, extension: &str) -> Option<String> {
        let prefix = self.blf_pickup_prefix.trim();
        let extension = extension.trim();
        if prefix.is_empty() || extension.is_empty() {
            return None;
        }
        Some(format!("{prefix}{extension}"))
    }

    /// The number the calls of this account are forwarded to.
    ///
    /// `None` when the account has no rule: an account with an empty
    /// (or blank) `forward_to` forwards nothing. The number is
    /// trimmed, because a rule that points at " " points at nothing —
    /// and the callers of this must not have to ask that question
    /// themselves.
    pub fn forward_target(&self) -> Option<&str> {
        let target = self.forward_to.trim();
        if target.is_empty() {
            None
        } else {
            Some(target)
        }
    }

    /// How long a call rings before it is forwarded.
    ///
    /// Zero seconds is the unconditional case: the call is forwarded
    /// the moment it arrives.
    pub fn forward_delay(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.forward_delay_sec))
    }
}

/// Per-account settings the call core needs but that do not belong in
/// the SIP layer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountProfile {
    /// Config uuid of the account.
    pub id: String,
    /// Human label, e.g. "Office".
    pub label: String,
    /// SIP user part, e.g. "104". Used as the event's `user`.
    pub user: String,
    /// Header that carries the caller's display name, e.g.
    /// "X-Caller-Name". Empty = do not use a header for this.
    pub caller_id_header: String,
    /// Header that carries the number the remote party dialled, e.g.
    /// "X-Dialed-Number". Empty = fall back to the captured
    /// Request-URI and then to the To-URI.
    pub dialed_number_header: String,
    /// Allowlist of extra headers that may leave the core — into
    /// plugins, webhooks and history. An empty list means "no extra
    /// headers", but the two headers above are always included when
    /// they are set, because they are what resolve the caller's
    /// identity in the first place.
    pub capture_headers: Vec<String>,
    /// Which CRM plugin handles this account. Empty = local contacts.
    pub crm_preset_id: String,
}

impl AccountProfile {
    /// The subset of `captured` that is allowed out of the core.
    ///
    /// `captured` is the raw set from the INVITE — it may contain
    /// anything the peer sent. Nothing leaves here without passing
    /// through this function. The allowlist is deliberate: capturing
    /// every header would leak session ids and unrelated PII into
    /// third-party endpoints.
    pub fn filter_headers(&self, captured: &HeaderMap) -> HeaderMap {
        let mut wanted: Vec<String> = self
            .capture_headers
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        for h in [&self.caller_id_header, &self.dialed_number_header] {
            let h = h.trim();
            if !h.is_empty() {
                wanted.push(h.to_ascii_lowercase());
            }
        }

        let mut out = HeaderMap::new();
        for (name, value) in captured {
            if wanted.contains(&name.to_ascii_lowercase()) {
                out.insert(name.clone(), value.clone());
            }
        }
        out
    }

    /// The caller's display name carried by the configured header.
    ///
    /// Empty when no identity header is configured or the header is
    /// absent — the caller then falls back to the contact lookup and
    /// then to the URI user-part.
    pub fn resolve_caller_id(&self, captured: &HeaderMap) -> String {
        if self.caller_id_header.trim().is_empty() {
            return String::new();
        }
        header_value(captured, &self.caller_id_header)
    }

    /// The number the remote party dialled, carried by the configured
    /// header.
    ///
    /// Empty when no identity header is configured or the header is
    /// absent — the caller then falls back to the captured
    /// Request-URI and then to the To-URI.
    pub fn resolve_dialed_number(&self, captured: &HeaderMap) -> String {
        if self.dialed_number_header.trim().is_empty() {
            return String::new();
        }
        header_value(captured, &self.dialed_number_header)
    }
}

/// Header lookup, case-insensitive on the name.
fn header_value(headers: &HeaderMap, name: &str) -> String {
    let needle = name.trim();
    if needle.is_empty() {
        return String::new();
    }
    for (key, value) in headers {
        if key.eq_ignore_ascii_case(needle) {
            return value.clone();
        }
    }
    String::new()
}

/// Epoch milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn filter_headers_keeps_only_the_allowlist() {
        let profile = AccountProfile {
            capture_headers: vec!["X-Ticket".into()],
            ..Default::default()
        };
        let captured = headers(&[
            ("X-Ticket", "T-1"),
            ("X-Secret", "leak"),
            ("Authorization", "leak"),
        ]);
        let filtered = profile.filter_headers(&captured);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered.get("X-Ticket").map(String::as_str), Some("T-1"));
    }

    #[test]
    fn filter_headers_always_keeps_the_identity_headers() {
        let profile = AccountProfile {
            caller_id_header: "X-Caller-Name".into(),
            dialed_number_header: "X-Dialed-Number".into(),
            capture_headers: vec![],
            ..Default::default()
        };
        let captured = headers(&[
            ("X-Caller-Name", "Alice"),
            ("X-Dialed-Number", "6666"),
            ("X-Other", "no"),
        ]);
        let filtered = profile.filter_headers(&captured);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.contains_key("X-Caller-Name"));
        assert!(filtered.contains_key("X-Dialed-Number"));
    }

    #[test]
    fn filter_headers_matches_case_insensitively() {
        let profile = AccountProfile {
            capture_headers: vec!["x-ticket".into()],
            ..Default::default()
        };
        let captured = headers(&[("X-Ticket", "T-1")]);
        assert_eq!(profile.filter_headers(&captured).len(), 1);
    }

    #[test]
    fn identity_header_lookup_is_case_insensitive() {
        let profile = AccountProfile {
            caller_id_header: "x-caller-name".into(),
            ..Default::default()
        };
        let captured = headers(&[("X-Caller-Name", "Alice")]);
        assert_eq!(profile.resolve_caller_id(&captured), "Alice");
        assert_eq!(profile.resolve_caller_id(&HeaderMap::new()), "");
    }

    #[test]
    fn password_never_leaves_through_serde() {
        let account = Account::new("Office", "example.com", "104", "s3cret", "udp");
        let json = serde_json::to_string(&account).unwrap();
        assert!(!json.contains("s3cret"));
        assert_eq!(account.public_view().password, "");
    }

    #[test]
    fn new_account_gets_a_uuid_and_timestamps() {
        let account = Account::new("Office", "example.com", "104", "", "udp");
        assert_eq!(account.id.len(), 36);
        assert!(account.created_at > 0);
        assert_eq!(account.updated_at, account.created_at);
    }

    #[test]
    fn the_pickup_number_is_the_prefix_and_the_extension() {
        // The Yealink way: `**` and the extension make `**104`.
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.blf_pickup_prefix = "**".to_string();
        assert_eq!(
            account.pickup_target("104").as_deref(),
            Some("**104"),
            "the pickup number is the prefix and the extension"
        );
    }

    #[test]
    fn a_pickup_without_a_prefix_picks_nothing_up() {
        // The feature is off until the user says which feature code the
        // server uses.
        let account = Account::new("Office", "example.com", "104", "", "udp");
        assert_eq!(account.pickup_target("104"), None);
    }

    #[test]
    fn a_pickup_without_an_extension_picks_nothing_up() {
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.blf_pickup_prefix = "**".to_string();
        assert_eq!(account.pickup_target(""), None);
        assert_eq!(account.pickup_target("   "), None);
    }

    #[test]
    fn the_pickup_prefix_is_trimmed() {
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.blf_pickup_prefix = "  **  ".to_string();
        assert_eq!(account.pickup_target(" 104 ").as_deref(), Some("**104"));
    }

    #[test]
    fn an_account_with_no_forwarding_rule_forwards_nothing() {
        // The rule is off until the user says where the calls go.
        let account = Account::new("Office", "example.com", "104", "", "udp");
        assert_eq!(account.forward_target(), None);
        assert_eq!(account.forward_delay(), std::time::Duration::ZERO);
    }

    #[test]
    fn a_blank_forwarding_rule_forwards_nothing() {
        // A rule that points at " " points at nothing.
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.forward_to = "   ".to_string();
        assert_eq!(account.forward_target(), None);
    }

    #[test]
    fn the_forwarding_target_is_the_number_it_points_at() {
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.forward_to = " 200 ".to_string();
        assert_eq!(account.forward_target(), Some("200"));
    }

    #[test]
    fn the_forwarding_delay_is_the_time_the_call_rings() {
        // A delay of N is the *no answer → forward* case.
        let mut account = Account::new("Office", "example.com", "104", "", "udp");
        account.forward_delay_sec = 15;
        assert_eq!(account.forward_delay(), std::time::Duration::from_secs(15));
    }
}
