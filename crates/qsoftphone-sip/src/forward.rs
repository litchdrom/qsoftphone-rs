//! Where an account's calls go, and how long they ring first.
//!
//! A forwarding rule is an account's own policy: an account can say
//! that everything that comes in goes somewhere else — at once, or
//! after the call has rung for a while. The rule lives in the SIP
//! layer because that is where the call is: the `302 Moved
//! Temporarily` that forwards it is a response to the INVITE, and the
//! timer that decides when it goes out belongs on the runtime with
//! everything else that answers a call.

use std::time::Duration;

/// The forwarding rule of one account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardRule {
    /// The number the calls are forwarded to.
    ///
    /// Empty = the rule is off. A bare number is made into a URI the
    /// way a dialled number is: the account's own registrar is the
    /// host, so the call lands in the realm it came in on.
    pub target: String,

    /// How long the call rings before it is forwarded.
    ///
    /// Zero = at once: the call is forwarded the moment it arrives and
    /// the user never hears it. Anything else is the *no answer →
    /// forward* case: the call rings for the user for that long, and
    /// then it goes.
    pub delay: Duration,
}

impl ForwardRule {
    /// A rule that sends the calls to a number, after a delay.
    ///
    /// The number is trimmed: a rule that points at nothing is a rule
    /// that is off, and a trailing space in a settings field is not a
    /// number.
    pub fn of(target: &str, delay: Duration) -> Self {
        Self {
            target: target.trim().to_string(),
            delay,
        }
    }

    /// Whether the rule forwards anything at all.
    pub fn is_on(&self) -> bool {
        !self.target.is_empty()
    }

    /// The number the calls go to.
    pub fn number(&self) -> &str {
        &self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_without_a_number_is_off() {
        // The empty target is the rule that is off, and a number with
        // a space around it is the same empty target.
        assert!(!ForwardRule::of("", Duration::ZERO).is_on());
        assert!(!ForwardRule::of("   ", Duration::ZERO).is_on());
        assert!(ForwardRule::of("200", Duration::ZERO).is_on());
    }

    #[test]
    fn the_target_is_trimmed() {
        // A settings field carries what the user typed, spaces and
        // all; the number that goes on the wire does not.
        let rule = ForwardRule::of("  200  ", Duration::ZERO);
        assert_eq!(rule.number(), "200");
    }

    #[test]
    fn a_delay_of_zero_means_at_once() {
        let rule = ForwardRule::of("200", Duration::ZERO);
        assert!(rule.delay.is_zero());
        let rule = ForwardRule::of("200", Duration::from_secs(5));
        assert_eq!(rule.delay, Duration::from_secs(5));
    }
}
