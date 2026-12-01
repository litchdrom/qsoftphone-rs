//! One account's SIP session.
//!
//! A session is the endpoint (one socket, one Via branch space), the
//! dialog layer that lives on it, and the dialogs that are currently
//! up. The registrar creates it and publishes it in the
//! [`SessionRegistry`]; the call layer finds it there.
//!
//! The split matters: the endpoint has to outlive a single
//! registration — a registered account is what a call is placed from,
//! and it is what an incoming INVITE arrives on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rsipstack::dialog::dialog::{DialogState, DialogStateSender, TerminatedReason};
use rsipstack::dialog::dialog_layer::DialogLayer;
use rsipstack::dialog::invite_dialog::InviteDialog;
use rsipstack::platform::CancellationToken;
use rsipstack::sip::Request;
use rsipstack::transaction::endpoint::Endpoint;
use rsipstack::transaction::transaction::TransactionEventSender;

use qsoftphone_core::config::AutoAnswerConfig;
use qsoftphone_core::model::account::Account;
use qsoftphone_core::sip::blf::{BlfState, DialogInfo, Presence};
use qsoftphone_media::{MediaConfig, MediaSession, VideoConfig, VideoSession};

use crate::blf::{BlfEvent, BlfLamp, BlfSubscription};
use crate::forward::ForwardRule;
use crate::inspector::PublicAddress;
use crate::summary::SummarySubscription;

/// One account's SIP session.
pub struct AccountSession {
    /// The account this session belongs to.
    pub account: Account,
    /// The endpoint: the socket and the transaction layer.
    pub endpoint: Endpoint,
    /// The dialog layer. One per endpoint.
    ///
    /// It is an `Arc` because `do_invite_async` needs one: the
    /// outbound INVITE has to be driven on the runtime, and the
    /// dialog layer is what owns it.
    pub dialog_layer: Arc<DialogLayer>,
    /// The address the registrar sees us at.
    pub public_address: PublicAddress,
    /// Cancelled when the account goes away.
    ///
    /// The calls wait on it. A call whose transport has gone cannot be
    /// carried on, and it must not be left on the screen either.
    pub token: CancellationToken,
    /// The dialogs we can still act on, keyed by SIP Call-ID.
    dialogs: Mutex<HashMap<String, InviteDialog>>,
    /// The media of the calls that are up, keyed by SIP Call-ID.
    ///
    /// The session is a handle: it is cheap to clone, and the mute
    /// flags are atomics. That is what lets the interface read the
    /// status of a call while the call is still being set up on
    /// another thread.
    media: Mutex<HashMap<String, MediaSession>>,
    /// The video of the calls that are up, keyed by SIP Call-ID.
    ///
    /// The video is a second stream beside the audio, with its own
    /// socket, its own port and its own threads — and it is the half
    /// that can be refused: a peer that does not want the picture
    /// answers without it, and the call goes on.
    video: Mutex<HashMap<String, VideoSession>>,
    /// The consultation leg of an attended transfer, keyed by the
    /// Call-ID of the call being transferred.
    ///
    /// The consultation is **our** leg: when the transfer succeeds it
    /// has to go with the original one, or it stays up holding the
    /// microphone for a call the user has already left.
    consultations: Mutex<HashMap<String, String>>,
    /// What each outgoing call was placed to, keyed by SIP Call-ID.
    ///
    /// The URI the user dialled. An attended transfer needs it: the
    /// `Refer-To` has to name the **target** of the consultation, and
    /// the dialog's own snapshot only carries the peer's Contact — which
    /// is the *server's* address when the call went through a PBX. A
    /// `Refer-To` that names the server is a transfer to the server.
    targets: Mutex<HashMap<String, String>>,
    /// The INVITE and the transaction of each call that is still
    /// ringing.
    ///
    /// A `302 Moved Temporarily` is a final response to the INVITE, and
    /// the transaction is what carries it. The transaction itself
    /// belongs to the dialog's handler, so what is kept here is the
    /// sender that the handler reads, and the INVITE the response is
    /// built from.
    ringing_calls: Mutex<HashMap<String, (Request, TransactionEventSender)>>,
    /// The state channel of each call, keyed by SIP Call-ID.
    ///
    /// The channel is what turns the dialog's state into the events the
    /// interface sees, and it is also how a call is ended **from the
    /// outside**: a forwarded call is over the moment the `302` goes
    /// out — the app is not in it any more, it moved it on — and the
    /// peer never says so, because a `302` is not a call that is hung
    /// up. The sender is kept here so that the forward can say so.
    state_senders: Mutex<HashMap<String, DialogStateSender>>,
    /// What the media of a call should be.
    ///
    /// The settings are global, as they were in the C++: the `media`
    /// section of the config file held the codec priorities for the
    /// whole application, not for one account.
    media_config: Arc<RwLock<MediaConfig>>,
    /// What the video of a call should be.
    ///
    /// Global as well: the camera is a device of the machine, and the
    /// video codecs are what the softphone speaks, not what one
    /// account speaks.
    video_config: Arc<RwLock<VideoConfig>>,
    /// Whether incoming calls are answered by themselves.
    ///
    /// Global as well: the setting is on for the whole application, or
    /// it is off. A per-account switch would be a thing to remember,
    /// and the user asked for the one that is not.
    auto_answer: Arc<RwLock<AutoAnswerConfig>>,
    /// Where this account's calls go, and how long they ring first.
    ///
    /// The rule is the **account's** own, and the user changes it
    /// while the app is running — so it lives behind a lock and the
    /// app writes through the handle. A rule that needed a
    /// re-registration to take effect would be a rule nobody would
    /// use.
    forward: Arc<RwLock<ForwardRule>>,
    /// The Busy Lamp Field subscriptions of this account, by extension.
    ///
    /// They live here because the `NOTIFY` that updates them arrives on
    /// this session's endpoint, and it has to be matched to the
    /// subscription it belongs to — by its Call-ID.
    blf: Mutex<HashMap<String, BlfSubscription>>,
    /// The message summary subscription of this account.
    ///
    /// There is one of them: the subscription is for **our own** address
    /// of record, and it says how many messages are waiting for us. It
    /// lives here for the same reason the Busy Lamp Field's do — the
    /// `NOTIFY` that updates it arrives on this session's endpoint and has
    /// to be matched to it, by its Call-ID.
    summary: Mutex<Option<SummarySubscription>>,
}

impl AccountSession {
    /// A session for an account and the endpoint it owns.
    pub fn new(
        account: Account,
        endpoint: Endpoint,
        public_address: PublicAddress,
        media_config: Arc<RwLock<MediaConfig>>,
        video_config: Arc<RwLock<VideoConfig>>,
        auto_answer: Arc<RwLock<AutoAnswerConfig>>,
    ) -> Arc<Self> {
        let dialog_layer = Arc::new(DialogLayer::new(endpoint.inner.clone()));
        // The rule comes with the account: the session is made for an
        // account, and the account says where its calls go.
        let forward = Arc::new(RwLock::new(ForwardRule::of(
            &account.forward_to,
            Duration::from_secs(u64::from(account.forward_delay_sec)),
        )));
        Arc::new(Self {
            account,
            endpoint,
            dialog_layer,
            public_address,
            token: CancellationToken::new(),
            dialogs: Mutex::new(HashMap::new()),
            media: Mutex::new(HashMap::new()),
            video: Mutex::new(HashMap::new()),
            consultations: Mutex::new(HashMap::new()),
            targets: Mutex::new(HashMap::new()),
            ringing_calls: Mutex::new(HashMap::new()),
            state_senders: Mutex::new(HashMap::new()),
            media_config,
            video_config,
            auto_answer,
            forward,
            blf: Mutex::new(HashMap::new()),
            summary: Mutex::new(None),
        })
    }

    /// End every call of this account.
    ///
    /// The sound card is closed and the RTP threads stop. This has to
    /// happen when the account is unregistered: a call that is still
    /// open would keep the microphone and the speaker, and the **next**
    /// call would find the device already in use — which is a buffer
    /// overrun on the capture side and a corrupted microphone.
    ///
    /// The token goes with it, so the calls watching it end too.
    pub fn close(&self) {
        self.token.cancel();
        let mut media = self.media.lock().expect("media lock");
        for (_, session) in media.drain() {
            session.stop();
        }
        // The camera goes with it: a call that is still open would
        // keep the camera, and the next one would find the device
        // already in use.
        let mut video = self.video.lock().expect("video lock");
        for (_, session) in video.drain() {
            session.stop();
        }
        self.dialogs.lock().expect("dialog lock").clear();
    }

    /// What the media of a call should be.
    pub fn media_config(&self) -> MediaConfig {
        self.media_config.read().expect("media settings").clone()
    }

    /// What the video of a call should be.
    pub fn video_config(&self) -> VideoConfig {
        self.video_config.read().expect("video settings").clone()
    }

    /// Whether incoming calls are answered by themselves.
    pub fn auto_answer(&self) -> AutoAnswerConfig {
        self.auto_answer
            .read()
            .expect("auto answer settings")
            .clone()
    }

    /// Where this account's calls go, and how long they ring first.
    pub fn forward(&self) -> ForwardRule {
        self.forward.read().expect("forward rule").clone()
    }

    /// The rule, set.
    ///
    /// The app sets it when the user saves the account, so a rule that
    /// was changed takes effect without the account being registered
    /// again.
    pub fn set_forward(&self, rule: ForwardRule) {
        *self.forward.write().expect("forward rule") = rule;
    }

    /// The shared handle to the rule.
    pub fn forward_handle(&self) -> Arc<RwLock<ForwardRule>> {
        self.forward.clone()
    }

    /// Remember a dialog so the UI can act on it later.
    pub fn remember(&self, call_id: &str, dialog: InviteDialog) {
        self.dialogs
            .lock()
            .expect("dialog lock")
            .insert(call_id.to_string(), dialog);
    }

    /// The dialog for a call, if it is still up.
    pub fn dialog(&self, call_id: &str) -> Option<InviteDialog> {
        self.dialogs
            .lock()
            .expect("dialog lock")
            .get(call_id)
            .cloned()
    }

    /// Forget a dialog that has ended.
    pub fn forget(&self, call_id: &str) {
        self.dialogs.lock().expect("dialog lock").remove(call_id);
        self.targets.lock().expect("targets lock").remove(call_id);
        self.ringing_calls
            .lock()
            .expect("ringing lock")
            .remove(call_id);
        self.state_senders
            .lock()
            .expect("state sender lock")
            .remove(call_id);
    }

    /// Remember the state channel of a call.
    ///
    /// The channel is the one the dialog's states go through, and the
    /// one that turns them into the events the interface sees.
    pub fn remember_states(&self, call_id: &str, sender: DialogStateSender) {
        self.state_senders
            .lock()
            .expect("state sender lock")
            .insert(call_id.to_string(), sender);
    }

    /// Say that a call is over.
    ///
    /// A forwarded call is over the moment the `302 Moved Temporarily`
    /// goes out: the app is not in it any more — it moved it on — and
    /// the peer will not say so, because a moved call is not a call
    /// that was hung up. The dialog stays in `Early` until something
    /// else finishes it, so without this the call would ring for ever
    /// on the screen and would never reach the history.
    ///
    /// The state goes through the same channel the dialog's own states
    /// go through, so the call's end is published in the one place that
    /// publishes a call's end.
    pub fn end_the_call(&self, call_id: &str, reason: TerminatedReason) {
        let Some(sender) = self
            .state_senders
            .lock()
            .expect("state sender lock")
            .get(call_id)
            .cloned()
        else {
            // The call is already over: it said so itself.
            return;
        };
        let Some(dialog) = self.dialog(call_id) else {
            return;
        };
        sender
            .send(DialogState::Terminated(dialog.id(), reason))
            .ok();
    }

    /// Remember the INVITE and the transaction of a call that is
    /// ringing.
    ///
    /// A `302 Moved Temporarily` is a final response to the INVITE: the
    /// transaction is what carries it, and the INVITE is what the
    /// response is built from.
    pub fn remember_ringing(
        &self,
        call_id: &str,
        request: Request,
        responder: TransactionEventSender,
    ) {
        self.ringing_calls
            .lock()
            .expect("ringing lock")
            .insert(call_id.to_string(), (request, responder));
    }

    /// The INVITE and the transaction of a call that is ringing.
    pub fn ringing_call(&self, call_id: &str) -> Option<(Request, TransactionEventSender)> {
        self.ringing_calls
            .lock()
            .expect("ringing lock")
            .get(call_id)
            .cloned()
    }

    /// Remember what a call was placed to.
    pub fn remember_target(&self, call_id: &str, target: String) {
        self.targets
            .lock()
            .expect("targets lock")
            .insert(call_id.to_string(), target);
    }

    /// What a call was placed to, if it was placed by us.
    pub fn target_of(&self, call_id: &str) -> Option<String> {
        self.targets
            .lock()
            .expect("targets lock")
            .get(call_id)
            .cloned()
    }

    /// The calls that are currently up.
    pub fn call_ids(&self) -> Vec<String> {
        self.dialogs
            .lock()
            .expect("dialog lock")
            .keys()
            .cloned()
            .collect()
    }

    /// Remember the media of a call.
    ///
    /// The session is created before the offer is built: the SDP has
    /// to name a port that is really bound, and the socket is what
    /// binds it.
    pub fn remember_media(&self, call_id: &str, media: MediaSession) {
        self.media
            .lock()
            .expect("media lock")
            .insert(call_id.to_string(), media);
    }

    /// The media of a call, if it is still up.
    pub fn media(&self, call_id: &str) -> Option<MediaSession> {
        self.media.lock().expect("media lock").get(call_id).cloned()
    }

    /// Forget the media of a call that has ended.
    ///
    /// The session drops the sound card and stops the RTP threads on
    /// the way out.
    pub fn forget_media(&self, call_id: &str) {
        if let Some(media) = self.media.lock().expect("media lock").remove(call_id) {
            media.stop();
        }
    }

    /// Remember the video of a call.
    ///
    /// The session is created before the offer is built: the SDP has
    /// to name a port that is really bound, and the socket is what
    /// binds it.
    pub fn remember_video(&self, call_id: &str, video: VideoSession) {
        self.video
            .lock()
            .expect("video lock")
            .insert(call_id.to_string(), video);
    }

    /// The video of a call, if it has any.
    pub fn video(&self, call_id: &str) -> Option<VideoSession> {
        self.video.lock().expect("video lock").get(call_id).cloned()
    }

    /// Forget the video of a call that has ended.
    ///
    /// The camera is let go of and the two threads stop on the way
    /// out — a camera that is held open keeps the other programs out
    /// of it.
    pub fn forget_video(&self, call_id: &str) {
        if let Some(video) = self.video.lock().expect("video lock").remove(call_id) {
            video.stop();
        }
    }

    /// Remember the consultation leg of an attended transfer.
    ///
    /// The transfer is started on one call and points at another; the
    /// second one has to be released with the first when the transfer
    /// works.
    pub fn remember_consultation(&self, call_id: &str, consultation_call_id: &str) {
        self.consultations
            .lock()
            .expect("consultations lock")
            .insert(call_id.to_string(), consultation_call_id.to_string());
    }

    /// The consultation leg of a transfer, taken out of the way.
    ///
    /// Taken, not copied: a transfer only has one consultation, and
    /// the leg is released exactly once.
    pub fn take_consultation(&self, call_id: &str) -> Option<String> {
        self.consultations
            .lock()
            .expect("consultations lock")
            .remove(call_id)
    }

    /// Remember a Busy Lamp Field subscription.
    pub fn remember_blf(&self, subscription: BlfSubscription) {
        self.blf
            .lock()
            .expect("blf lock")
            .insert(subscription.extension.clone(), subscription);
    }

    /// Forget a subscription: the extension is not watched any more.
    pub fn forget_blf(&self, extension: &str) {
        self.blf.lock().expect("blf lock").remove(extension);
    }

    /// The lamps of this account.
    ///
    /// Sorted by extension, so the panel does not shuffle itself every
    /// time it is drawn.
    pub fn blf_lamps(&self) -> Vec<BlfLamp> {
        let mut lamps: Vec<BlfLamp> = self
            .blf
            .lock()
            .expect("blf lock")
            .values()
            .map(|subscription| subscription.lamp())
            .collect();
        lamps.sort_by(|a, b| a.extension.cmp(&b.extension));
        lamps
    }

    /// The subscriptions of this account.
    pub fn blf_subscriptions(&self) -> HashMap<String, BlfSubscription> {
        self.blf.lock().expect("blf lock").clone()
    }

    /// The subscription a `NOTIFY` belongs to.
    ///
    /// The Call-ID is what the two have in common: the server sends
    /// the `NOTIFY` on the dialog the SUBSCRIBE created.
    pub fn blf_by_call_id(&self, call_id: &str) -> Option<BlfSubscription> {
        self.blf
            .lock()
            .expect("blf lock")
            .values()
            .find(|subscription| {
                subscription.dialog.call_id == call_id || subscription.presence.call_id == call_id
            })
            .cloned()
    }

    /// Which event a `NOTIFY` belongs to.
    ///
    /// The two events are served on two dialogs with two Call-IDs, and
    /// the body is different in each: the `dialog` event comes back as
    /// a `dialog-info+xml` document and the `presence` event as a PIDF
    /// one. The Call-ID says which of the two this is.
    pub fn blf_event_of(&self, call_id: &str) -> Option<BlfEvent> {
        let subscriptions = self.blf.lock().expect("blf lock");
        let subscription = subscriptions.values().find(|subscription| {
            subscription.dialog.call_id == call_id || subscription.presence.call_id == call_id
        })?;
        if subscription.dialog.call_id == call_id {
            Some(BlfEvent::Dialog)
        } else {
            Some(BlfEvent::Presence)
        }
    }

    /// Apply a state that arrived for one of the subscriptions.
    ///
    /// What comes back is the **lamp's** state: the document is read,
    /// the dialogs are kept, and what they add up to is the answer.
    pub fn apply_blf(&self, call_id: &str, info: &DialogInfo) -> Option<BlfState> {
        let mut subscriptions = self.blf.lock().expect("blf lock");
        let subscription = subscriptions
            .values_mut()
            .find(|subscription| subscription.dialog.call_id == call_id)?;
        Some(subscription.tracker.apply(info))
    }

    /// Apply a presence that arrived for one of the subscriptions.
    ///
    /// It is the other half of the lamp: the `dialog` event says what
    /// the extension is doing, and the `presence` event says whether it
    /// is there at all.
    pub fn apply_presence(&self, call_id: &str, presence: &Presence) -> Option<BlfState> {
        let mut subscriptions = self.blf.lock().expect("blf lock");
        let subscription = subscriptions
            .values_mut()
            .find(|subscription| subscription.presence.call_id == call_id)?;
        Some(subscription.tracker.apply_presence(presence))
    }

    /// Remember the tag the server put on its `To`.
    ///
    /// The refresh is an in-dialog SUBSCRIBE, and an in-dialog request
    /// carries the tags of the dialog it belongs to.
    pub fn set_blf_to_tag(&self, call_id: &str, tag: &str) {
        let mut subscriptions = self.blf.lock().expect("blf lock");
        for subscription in subscriptions.values_mut() {
            if subscription.dialog.call_id == call_id {
                subscription.dialog.to_tag = tag.to_string();
            } else if subscription.presence.call_id == call_id {
                subscription.presence.to_tag = tag.to_string();
            }
        }
    }

    /// Remember the CSeq of the last SUBSCRIBE that was sent.
    pub fn set_blf_cseq(&self, call_id: &str, cseq: u32) {
        let mut subscriptions = self.blf.lock().expect("blf lock");
        for subscription in subscriptions.values_mut() {
            if subscription.dialog.call_id == call_id {
                subscription.dialog.cseq = cseq;
            } else if subscription.presence.call_id == call_id {
                subscription.presence.cseq = cseq;
            }
        }
    }

    /// The Call-ID, the CSeq and the two tags of a subscription, for
    /// the refresh.
    ///
    /// The two events are refreshed on their own: each of them has its
    /// own dialog, its own Call-ID and its own lifetime.
    pub fn blf_refresh_of(
        &self,
        extension: &str,
        event: BlfEvent,
    ) -> Option<(String, u32, String, String)> {
        let subscriptions = self.blf.lock().expect("blf lock");
        let subscription = subscriptions.get(extension)?;
        let handle = match event {
            BlfEvent::Dialog => &subscription.dialog,
            BlfEvent::Presence => &subscription.presence,
        };
        Some((
            handle.call_id.clone(),
            handle.cseq,
            handle.from_tag.clone(),
            handle.to_tag.clone(),
        ))
    }

    /// Remember the message summary subscription.
    pub fn remember_summary(&self, subscription: SummarySubscription) {
        *self.summary.lock().expect("summary lock") = Some(subscription);
    }

    /// The subscription a `NOTIFY` belongs to.
    ///
    /// The Call-ID is what the two have in common: the server sends the
    /// `NOTIFY` on the dialog the SUBSCRIBE created.
    pub fn summary_by_call_id(&self, call_id: &str) -> Option<SummarySubscription> {
        let summary = self.summary.lock().expect("summary lock");
        summary
            .as_ref()
            .filter(|subscription| subscription.call_id == call_id)
            .cloned()
    }

    /// Remember the tag the server put on its `To`.
    ///
    /// The refresh is an in-dialog SUBSCRIBE, and it has to carry the
    /// tags of the dialog it belongs to.
    pub fn set_summary_to_tag(&self, call_id: &str, tag: &str) {
        let mut summary = self.summary.lock().expect("summary lock");
        if let Some(subscription) = summary.as_mut() {
            if subscription.call_id == call_id {
                subscription.to_tag = tag.to_string();
            }
        }
    }

    /// Remember the CSeq of the last SUBSCRIBE that was sent.
    pub fn set_summary_cseq(&self, call_id: &str, cseq: u32) {
        let mut summary = self.summary.lock().expect("summary lock");
        if let Some(subscription) = summary.as_mut() {
            if subscription.call_id == call_id {
                subscription.cseq = cseq;
            }
        }
    }

    /// The Call-ID, the CSeq and the two tags of the subscription, for
    /// the refresh.
    pub fn summary_refresh_of(&self) -> Option<(String, u32, String, String)> {
        let summary = self.summary.lock().expect("summary lock");
        let subscription = summary.as_ref()?;
        Some((
            subscription.call_id.clone(),
            subscription.cseq,
            subscription.from_tag.clone(),
            subscription.to_tag.clone(),
        ))
    }
}

/// The live sessions, keyed by account id.
///
/// The registrar publishes into it, the call layer reads from it. It is
/// cloned by handle, so both hold the same map.
#[derive(Clone, Default)]
pub struct SessionRegistry {
    inner: Arc<Mutex<HashMap<String, Arc<AccountSession>>>>,
    /// What the media of a call should be.
    media_config: Arc<RwLock<MediaConfig>>,
    /// What the video of a call should be.
    video_config: Arc<RwLock<VideoConfig>>,
    /// Whether incoming calls are answered by themselves.
    auto_answer: Arc<RwLock<AutoAnswerConfig>>,
}

impl SessionRegistry {
    /// A new, empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// The media settings, read.
    pub fn media_config(&self) -> MediaConfig {
        self.media_config.read().expect("media settings").clone()
    }

    /// The video settings, read.
    pub fn video_config(&self) -> VideoConfig {
        self.video_config.read().expect("video settings").clone()
    }

    /// The video settings, set.
    ///
    /// The registrar and the call layer both read them, so they are
    /// shared: a codec the user picks has to reach the offer that is
    /// built.
    pub fn set_video_config(&self, config: VideoConfig) {
        *self.video_config.write().expect("video settings") = config;
    }

    /// The shared handle to the video settings.
    pub fn video_config_handle(&self) -> Arc<RwLock<VideoConfig>> {
        self.video_config.clone()
    }

    /// The media settings, set.
    ///
    /// The registrar and the call layer both read them, so they are
    /// shared: a codec the user picks has to reach the offer the
    /// registrar's side builds.
    pub fn set_media_config(&self, config: MediaConfig) {
        *self.media_config.write().expect("media settings") = config;
    }

    /// The shared handle to the media settings.
    pub fn media_config_handle(&self) -> Arc<RwLock<MediaConfig>> {
        self.media_config.clone()
    }

    /// The auto-answer settings, read.
    pub fn auto_answer(&self) -> AutoAnswerConfig {
        self.auto_answer
            .read()
            .expect("auto answer settings")
            .clone()
    }

    /// The auto-answer settings, set.
    ///
    /// The setting is global, so one handle serves every account: the
    /// user asked for the one switch, not one per account.
    pub fn set_auto_answer(&self, config: AutoAnswerConfig) {
        *self.auto_answer.write().expect("auto answer settings") = config;
    }

    /// The shared handle to the auto-answer settings.
    pub fn auto_answer_handle(&self) -> Arc<RwLock<AutoAnswerConfig>> {
        self.auto_answer.clone()
    }

    /// Publish a session under its account id.
    pub fn insert(&self, account_id: &str, session: Arc<AccountSession>) {
        self.inner
            .lock()
            .expect("session lock")
            .insert(account_id.to_string(), session);
    }

    /// The session for an account, if it has one.
    pub fn get(&self, account_id: &str) -> Option<Arc<AccountSession>> {
        self.inner
            .lock()
            .expect("session lock")
            .get(account_id)
            .cloned()
    }

    /// Drop a session — the account was unregistered, or the app is
    /// shutting down.
    ///
    /// The session is **closed** on the way out: the calls of that
    /// account end, and their sound cards are closed. A session that
    /// was only dropped would leave the microphone open, and the next
    /// call would find the device in use.
    pub fn remove(&self, account_id: &str) {
        if let Some(session) = self.inner.lock().expect("session lock").remove(account_id) {
            session.close();
        }
    }

    /// How many sessions are live.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("session lock").len()
    }

    /// Whether no session is live.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsipstack::platform::CancellationToken;
    use rsipstack::sip::Transport;

    #[test]
    fn a_registry_starts_empty() {
        let registry = SessionRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.get("acct-1").is_none());
    }

    #[tokio::test]
    async fn a_session_can_be_published_and_found() {
        let token = CancellationToken::new();
        let endpoint = crate::build_endpoint(Transport::Udp, 0, token.clone(), None)
            .await
            .expect("endpoint");
        let account = Account::new("Office", "example.com", "104", "pw", "udp");
        let registry = SessionRegistry::new();
        let session = AccountSession::new(
            account,
            endpoint,
            PublicAddress::default(),
            registry.media_config_handle(),
            registry.video_config_handle(),
            registry.auto_answer_handle(),
        );

        registry.insert("acct-1", session.clone());

        assert_eq!(registry.len(), 1);
        assert!(registry.get("acct-1").is_some());
        assert!(registry.get("acct-2").is_none());

        // The registry is a handle, not a copy: the session the call
        // layer finds is the one the registrar published.
        assert!(Arc::ptr_eq(
            &registry.get("acct-1").expect("session"),
            &session
        ));

        registry.remove("acct-1");
        assert!(registry.is_empty());
    }

    #[tokio::test]
    async fn closing_a_session_stops_its_calls() {
        // The bug this fixes: the user unregisters in the middle of a
        // call, and the call's sound card stays open. The next call
        // then finds the device in use — a buffer overrun on the
        // capture side and a corrupted microphone.
        let token = CancellationToken::new();
        let endpoint = crate::build_endpoint(Transport::Udp, 0, token.clone(), None)
            .await
            .expect("endpoint");
        let account = Account::new("Office", "example.com", "104", "pw", "udp");
        let registry = SessionRegistry::new();
        let session = AccountSession::new(
            account,
            endpoint,
            PublicAddress::default(),
            registry.media_config_handle(),
            registry.video_config_handle(),
            registry.auto_answer_handle(),
        );

        // The transport, not the sound card: the test must not open a
        // microphone on the machine it runs on.
        let media = MediaSession::new(&MediaConfig::default()).expect("media");
        media.start_transport();
        assert!(media.is_running(), "the media is not running");
        session.remember_media("call-1", media.clone());

        session.close();

        assert!(!media.is_running(), "the media is still running");
        assert!(
            session.media("call-1").is_none(),
            "the media was left on the account"
        );
        assert!(session.token.is_cancelled(), "the calls were not told");
    }

    #[tokio::test]
    async fn removing_a_session_closes_it() {
        // The registry is where the registrar puts a session and where
        // it takes it away again. Taking it away has to **close** it:
        // a session that was only dropped would leave its sound card
        // open.
        let token = CancellationToken::new();
        let endpoint = crate::build_endpoint(Transport::Udp, 0, token.clone(), None)
            .await
            .expect("endpoint");
        let account = Account::new("Office", "example.com", "104", "pw", "udp");
        let registry = SessionRegistry::new();
        let session = AccountSession::new(
            account,
            endpoint,
            PublicAddress::default(),
            registry.media_config_handle(),
            registry.video_config_handle(),
            registry.auto_answer_handle(),
        );

        let media = MediaSession::new(&MediaConfig::default()).expect("media");
        media.start_transport();
        session.remember_media("call-1", media.clone());

        registry.insert("acct-1", session.clone());
        registry.remove("acct-1");

        assert!(registry.is_empty());
        assert!(!media.is_running(), "the media is still running");
        assert!(session.token.is_cancelled(), "the calls were not told");
    }
}
