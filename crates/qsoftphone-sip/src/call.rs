//! The call layer.
//!
//! M2: place a call, answer one, hang up, send DTMF.
//!
//! The layer sits on rsipstack's dialog API. Two things about that
//! API are worth knowing before reading the code, because both of them
//! are easy to get wrong:
//!
//! * **A response only reaches the wire if somebody is driving the
//!   transaction.** `InviteDialog::ringing`, `accept` and `reject` put
//!   the response on a queue; it is sent when `InviteDialog::handle`
//!   is running. Without that loop the 180 Ringing of §5.4 never
//!   leaves the machine.
//! * **The dialog's state channel is the only view of the call.** It
//!   carries the provisional responses, the confirmation, the
//!   termination and every in-dialog request (the DTMF `INFO`).
//!
//! §5.5 is why nothing here forces a status code: the hangup path
//! lets the stack pick, exactly as the C++ does — `200 OK` for an
//! established call, `603 Decline` for an incoming call that is still
//! ringing, `CANCEL` for one of ours that has not been answered.

use std::fmt;
use std::sync::Arc;

use rsipstack::dialog::authenticate::Credential;
use rsipstack::dialog::dialog::{Dialog, DialogState, TerminatedReason};
use rsipstack::dialog::invitation::InviteOption;
use rsipstack::dialog::invite_dialog::InviteDialog;
use rsipstack::sip::event_packages::parse_info_dtmf;
use rsipstack::sip::{Auth, Header, HeadersExt, Scheme, StatusCode, ToTypedHeader, Uri};
use rsipstack::transaction::Transaction;
use rsipstack::transaction::key::TransactionRole;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{info, warn};

use qsoftphone_core::config::AutoAnswerConfig;
use qsoftphone_core::model::account::Account;
use qsoftphone_core::model::call_event::{CallEvent, CallEventType, Direction};
use qsoftphone_core::sip::custom_headers::{self, HeaderVars};
use qsoftphone_core::sip::identity;
use qsoftphone_core::sip::refer::{
    ReferRequest, TransferProgress, attended_transfer, blind_transfer, feature_code_sequence,
};
use qsoftphone_core::sip::uri::normalise_sip_target;
use qsoftphone_core::wake::Wake;
use qsoftphone_media::{
    Codec, MediaConfig, MediaSession, MediaStatus, VideoCodec, VideoConfig, VideoFrame,
    VideoSession, VideoStatus, h264,
};

use crate::endpoint::split_host_port;
use crate::sdp;
use crate::session::{AccountSession, SessionRegistry};
use crate::transfer::{consultation_of, refer_progress};

/// How long a DTMF digit lasts, in milliseconds.
const DTMF_DURATION_MS: u32 = 100;

/// The pause between two digits of a feature code, in milliseconds.
///
/// The server matches the code as a dialplan pattern, so the digits
/// have to arrive as a sequence rather than as one burst.
const DTMF_INTERDIGIT_MS: u64 = 60;

/// Why a call could not be started or driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The account is not registered, so there is no endpoint to call
    /// from.
    NotRegistered,
    /// There is no such call.
    NoSuchCall,
    /// The target could not be turned into a SIP URI.
    BadTarget(String),
    /// The SIP stack refused.
    Sip(String),
    /// The consultation cannot be pointed at yet.
    ///
    /// The `Replaces` names the consultation's dialog by three things
    /// (RFC 3891 §3.1), and one of them — the tag the peer put on its
    /// `To` — only arrives when the call first rings. A transfer that
    /// names the dialog without it finds nothing, and the server
    /// answers "no route to target".
    ConsultationNotNamed,
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegistered => write!(f, "the account is not registered"),
            Self::NoSuchCall => write!(f, "there is no such call"),
            Self::BadTarget(target) => write!(f, "{target} is not a SIP URI"),
            Self::Sip(e) => write!(f, "{e}"),
            Self::ConsultationNotNamed => {
                write!(f, "the consultation has not been named by the server yet")
            }
        }
    }
}

impl std::error::Error for CallError {}

/// A call event, and the account it belongs to.
///
/// The [`CallEvent`] itself is the canonical contract — the C++'s
/// `CallEvent::toJson()`. The account id travels next to it because
/// the Rust app keys accounts by UUID while the C++ used a small
/// integer; the numeric `account_id` inside the event stays unset
/// until the REST layer (M6) defines the mapping. The account's
/// extension is in `user`.
#[derive(Debug, Clone)]
pub struct CallUpdate {
    /// The account the call belongs to.
    pub account_id: String,
    /// The canonical event.
    pub event: CallEvent,
}

/// The channel the call events travel over.
///
/// The registrar reports an incoming call through it, and the UI
/// drains it. The [`CallManager`] holds the receiving end; the bus is
/// a handle that can be cloned.
///
/// The bus also carries the **wake**: an event on this channel is
/// something the user has to see, so the window is asked to be drawn
/// again as soon as the event is on its way.
#[derive(Clone)]
pub struct CallBus {
    sender: UnboundedSender<CallUpdate>,
    wake: Wake,
}

impl CallBus {
    /// A bus, and the end the UI drains.
    pub fn new() -> (Self, UnboundedReceiver<CallUpdate>) {
        let (sender, receiver) = unbounded_channel();
        (
            Self {
                sender,
                wake: Wake::new(),
            },
            receiver,
        )
    }

    /// Publish an event.
    pub fn publish(&self, account_id: &str, event: CallEvent) {
        let _ = self.sender.send(CallUpdate {
            account_id: account_id.to_string(),
            event,
        });
        // The event is on the channel; the window has to hear about it.
        self.wake.wake();
    }

    /// The handle the other producers use to wake the interface.
    ///
    /// The registration, the Busy Lamp Field and the app's own workers
    /// all wake the same window, and they all get the handle from here:
    /// one wake, one window.
    pub fn wake(&self) -> Wake {
        self.wake.clone()
    }
}

/// Drives the calls of every registered account.
///
/// The UI never touches the network: it asks for a call here and
/// reads the events that come back over a channel.
pub struct CallManager {
    sessions: SessionRegistry,
    bus: CallBus,
    receiver: UnboundedReceiver<CallUpdate>,
    /// The runtime the call tasks run on.
    handle: tokio::runtime::Handle,
}

impl CallManager {
    /// A new manager. It shares the session registry with the
    /// registrar, which is what publishes the live endpoints into it.
    pub fn new(
        handle: tokio::runtime::Handle,
        sessions: SessionRegistry,
        bus: CallBus,
        receiver: UnboundedReceiver<CallUpdate>,
    ) -> Self {
        Self {
            sessions,
            bus,
            receiver,
            handle,
        }
    }

    /// Set what the media of a call should be.
    ///
    /// The codecs are the ones the offer names, in the order they are
    /// preferred; the first one this build speaks is the one the peer
    /// is asked for. The devices are named by their system name, and
    /// an empty name means the system default.
    ///
    /// The settings are shared with the registrar, so a codec the user
    /// picks reaches the offer that the registrar's side builds.
    pub fn set_media_config(&mut self, config: MediaConfig) {
        self.sessions.set_media_config(config);
    }

    /// What the media of a call should be.
    pub fn media_config(&self) -> MediaConfig {
        self.sessions.media_config()
    }

    /// Set what the video of a call should be.
    ///
    /// The codecs are the ones the offer names, in the order they are
    /// preferred; the first one this build speaks is the one the peer
    /// is asked for. The camera is named by its system name, and an
    /// empty name means the first camera the machine has.
    pub fn set_video_config(&mut self, config: VideoConfig) {
        self.sessions.set_video_config(config);
    }

    /// What the video of a call should be.
    pub fn video_config(&self) -> VideoConfig {
        self.sessions.video_config()
    }

    /// The session registry, for the registrar to publish into.
    pub fn sessions(&self) -> SessionRegistry {
        self.sessions.clone()
    }

    /// Drain the call events that arrived since the last call.
    ///
    /// The UI calls this at the top of every frame (§3).
    pub fn drain(&mut self) -> Vec<CallUpdate> {
        let mut out = Vec::new();
        while let Ok(update) = self.receiver.try_recv() {
            out.push(update);
        }
        out
    }

    /// Place a call.
    ///
    /// `target` may be a bare number (`6666`), a SIP URI, or a URI
    /// with a display name. A bare number is dialled at the
    /// registrar, the way the C++ does it.
    ///
    /// This is called from the UI thread, which is **not** inside the
    /// tokio runtime — `eframe` owns the main thread and the SIP
    /// stack runs on a runtime of its own. rsipstack drives the
    /// INVITE from a task it spawns with `tokio::spawn`, and
    /// `tokio::spawn` panics when the calling thread has no runtime.
    /// The runtime's context is therefore entered around the call;
    /// without it, placing a call takes the whole app down before a
    /// single byte goes out.
    pub fn place_call(&mut self, account_id: &str, target: &str) -> Result<String, CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let video_config = self.sessions.video_config();
        place_call_on(
            &session,
            &self.bus,
            &self.handle,
            account_id,
            target,
            video_config,
        )
    }

    /// Answer an incoming call.
    ///
    /// The `200 OK` carries the SDP and a NAT-aware Contact.
    ///
    /// The SDP is the **answer** to the offer the peer sent, not a
    /// fixed body: RFC 3264 §6 says the answer may only name media
    /// formats the offer listed, and a peer that offered only G.711
    /// A-law would hang up on a fixed G.711 µ-law answer.
    ///
    /// The port in it is the one the RTP socket is bound to, so the
    /// peer's audio arrives somewhere.
    pub fn answer(&self, account_id: &str, call_id: &str) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        answer_call(&session, call_id)
    }

    /// Whether incoming calls are answered by themselves.
    ///
    /// The setting is global: one switch for the whole application, and
    /// every account answers or none of them does.
    pub fn set_auto_answer(&self, config: AutoAnswerConfig) {
        self.sessions.set_auto_answer(config);
    }

    /// The auto-answer settings, as they are now.
    ///
    /// The settings the call layer works by — not the ones in the file,
    /// which may be older.
    pub fn auto_answer(&self) -> AutoAnswerConfig {
        self.sessions.auto_answer()
    }

    /// Decline an incoming call.
    ///
    /// §5.5: the stack's default is `603 Decline` for a call that is
    /// still ringing, and that is what the C++ sent.
    pub fn decline(&self, account_id: &str, call_id: &str) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;
        dialog
            .reject(None, None)
            .map_err(|e| CallError::Sip(e.to_string()))
    }

    /// Redirect a call that is still ringing.
    ///
    /// A `302 Moved Temporarily` (RFC 3261 §21.4): the caller is told
    /// to try somewhere else, and where is in the `Contact`. The call
    /// is never answered — this is forwarding without answering, and it
    /// is what a PBX does when a call is redirected.
    ///
    /// The target is a number or a SIP URI, and it is made into a URI
    /// the same way a dialled number is: a bare number goes to the
    /// account's registrar.
    pub fn redirect(&self, account_id: &str, call_id: &str, target: &str) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;

        CallManager::redirect_ringing(&session, call_id, target)?;
        // The call is over **here**: the app is not in it any more, it
        // moved it on. The peer will not say so — a moved call is not a
        // call that was hung up — so the app says so itself, and the
        // history gets the row.
        session.end_the_call(
            call_id,
            TerminatedReason::UasOther(StatusCode::MovedTemporarily),
        );
        Ok(())
    }

    /// Forward a call that is still ringing.
    ///
    /// A `302 Moved Temporarily` (RFC 3261 §21.4): the caller is told
    /// to try somewhere else, and where to try it is in the `Contact`.
    /// The call is never answered — this is forwarding without
    /// answering, and it is what a PBX does when a call is redirected.
    ///
    /// The target is a number or a SIP URI, and it is made into a URI
    /// the same way a dialled number is: a bare number goes to the
    /// account's registrar, so the call lands in the realm it came in
    /// on.
    ///
    /// This is the one place the redirect is built, because there are
    /// two ways to ask for it: the user presses **Forward** on the
    /// incoming-call screen, or the account's rule sends the call on
    /// its own.
    pub(crate) fn redirect_ringing(
        session: &AccountSession,
        call_id: &str,
        target: &str,
    ) -> Result<(), CallError> {
        let (request, responder) = session.ringing_call(call_id).ok_or(CallError::NoSuchCall)?;

        let target_uri = normalise_sip_target(target, &session.account.registrar);
        let uri: Uri = target_uri
            .parse()
            .map_err(|_| CallError::BadTarget(target_uri.clone()))?;

        let mut response = crate::incoming::make_response(&request, StatusCode::MovedTemporarily);
        // RFC 3261 §21.4: the 3xx carries where to try next.
        response
            .headers
            .push(rsipstack::sip::headers::typed::Contact::from(uri).into());

        responder
            .send(rsipstack::transaction::transaction::TransactionEvent::Respond(response))
            .map_err(|_| CallError::NoSuchCall)?;

        tracing::info!(call_id = %call_id, target = %target_uri, "the call was redirected");
        Ok(())
    }

    /// Hang up.
    ///
    /// §5.5: no status code is forced. The stack picks the right one
    /// for the state and the role — `BYE` for an established call,
    /// `CANCEL` for one of ours that has not been answered yet, and
    /// `603 Decline` for an incoming call that is still ringing.
    ///
    /// The three cases are the ones pjsua_call_hangup picks when the
    /// status code is left at zero (see the C++ `SipCall::hangup`).
    /// rsipstack's own `hangup()` covers two of them: it cancels an
    /// early call of ours and it says `BYE` on a confirmed one — but
    /// it is a no-op for an early *incoming* call, which has to be
    /// declined instead.
    pub fn hangup(&self, account_id: &str, call_id: &str) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;

        let early = matches!(
            dialog.state(),
            DialogState::Calling(_) | DialogState::Trying(_) | DialogState::Early(_, _)
        );
        let is_server = dialog.role() == TransactionRole::Server;

        if early && is_server {
            // A call that is still ringing on our side: decline it.
            // The stack's default is 603 Decline — the same code the
            // C++ sent.
            dialog
                .reject(None, None)
                .map_err(|e| CallError::Sip(e.to_string()))?;
            return Ok(());
        }

        let call_id = call_id.to_string();
        self.handle.spawn(async move {
            if let Err(e) = dialog.hangup().await {
                warn!(call_id = %call_id, error = %e, "the hangup failed");
            }
        });
        Ok(())
    }

    /// Send a DTMF digit.
    ///
    /// RFC 4733 over `INFO`: the media plane is M4, and RFC 2833 needs
    /// it.
    pub fn send_dtmf(&self, account_id: &str, call_id: &str, digit: &str) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;

        let headers = vec![Header::ContentType(sdp::DTMF_RELAY_CONTENT_TYPE.into())];
        let body = sdp::dtmf_relay_body(digit, DTMF_DURATION_MS);
        let call_id = call_id.to_string();
        self.handle.spawn(async move {
            if let Err(e) = dialog.info(Some(headers), Some(body)).await {
                warn!(call_id = %call_id, error = %e, "the DTMF could not be sent");
            }
        });
        Ok(())
    }

    /// Transfer a call to another target — the blind transfer of §5.6.
    ///
    /// The REFER goes to the peer we are talking to, and the
    /// `Refer-To` names the new target: that peer is the one who has
    /// to put the new leg up (RFC 3515).
    ///
    /// The peer answers `202 Accepted` and then reports the progress
    /// of the new leg over a NOTIFY (RFC 3515 §3.4); that progress
    /// arrives as a [`CallEventType::TransferProgress`] event, and the
    /// original leg is released when it says the new leg is answered.
    pub fn transfer_blind(
        &self,
        account_id: &str,
        call_id: &str,
        target: &str,
    ) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let account = session.account.clone();
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;

        let target_uri = normalise_sip_target(target, &account.registrar);
        // A target that is not a URI cannot be referred to.
        target_uri
            .parse::<Uri>()
            .map_err(|_| CallError::BadTarget(target_uri.clone()))?;

        let peer = dialog.snapshot().remote_uri.to_string();
        let refer = blind_transfer(&peer, &target_uri);
        self.send_refer(account_id, call_id, dialog, refer)
    }

    /// Transfer a call to a consultation that is already up — the
    /// attended transfer of §5.6 (RFC 5589).
    ///
    /// The `Refer-To` names the consultation and carries the
    /// consultation's dialog identifier, so the peer bridges to the
    /// call that is already up instead of dialling a new target.
    ///
    /// The consultation does **not** have to be answered: it only has
    /// to be **up** and named. The transfer is completed by the server
    /// — it holds the transfer and bridges when the target answers —
    /// so the user can finish the transfer while the target is still
    /// ringing.
    ///
    /// The consultation is **our** leg, so when the transfer works it
    /// is released together with the original one.
    pub fn transfer_attended(
        &self,
        account_id: &str,
        call_id: &str,
        consultation_call_id: &str,
    ) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;
        let consultation = session
            .dialog(consultation_call_id)
            .ok_or(CallError::NoSuchCall)?;

        let peer = dialog.snapshot().remote_uri.to_string();
        let mut consultation = consultation_of(&consultation);

        // The `Replaces` names the consultation's dialog by its
        // Call-ID and its two tags (RFC 3891 §3.1). The peer's tag
        // arrives with the first response that carries one — the `180
        // Ringing` — so a consultation that has not rung yet cannot be
        // named, and a transfer that names it finds nothing: the
        // server says "no route to target" and takes the transfer for
        // one to another machine.
        if !consultation.is_named() {
            return Err(CallError::ConsultationNotNamed);
        }

        // The `Refer-To` names the **target** of the consultation — the
        // third party the user dialled, not the server's own Contact
        // URI. pjsip does the same: it takes the consult call's remote
        // URI, which is the third party's address.
        //
        // It matters for the fallback: when the peer cannot match the
        // `Replaces`, it dials the `Refer-To` instead. A `Refer-To` that
        // names the server is a transfer to the server.
        if let Some(target) = session.target_of(consultation_call_id) {
            consultation.uri = target;
        }

        let refer = attended_transfer(&peer, &consultation);

        self.send_refer(account_id, call_id, dialog, refer)?;

        // The consultation goes with the original leg when the
        // transfer works, so the watcher has to know which one it is.
        // This is after the send: a REFER that never went out has no
        // consultation to remember.
        session.remember_consultation(call_id, consultation_call_id);
        Ok(())
    }

    /// Send the REFER itself.
    ///
    /// The dialog has to be up: a REFER on a call that is not
    /// established is a REFER the stack throws away without saying
    /// so.
    ///
    /// The `Replaces` header goes with it when there is one: it is how
    /// the peer finds the dialog the transfer points at (RFC 3891
    /// §3.1). The `Refer-To` carries the same dialog as a URI
    /// parameter (RFC 3515 §2.1) — a server reads one or the other,
    /// and Asterisk reads the header.
    fn send_refer(
        &self,
        account_id: &str,
        call_id: &str,
        dialog: InviteDialog,
        refer: ReferRequest,
    ) -> Result<(), CallError> {
        if !matches!(dialog.state(), DialogState::Confirmed(_, _)) {
            return Err(CallError::Sip("the call is not up yet".to_string()));
        }

        let account_id = account_id.to_string();
        let call_id = call_id.to_string();
        let bus = self.bus.clone();
        let refer_to = refer.refer_to.clone();
        let headers = refer
            .replaces
            .as_ref()
            .map(|replaces| vec![Header::Other("Replaces".to_string(), replaces.clone())]);
        self.handle.spawn(async move {
            let response = match dialog.refer(refer_to, headers, None).await {
                Ok(response) => response,
                Err(e) => {
                    warn!(call_id = %call_id, error = %e, "the REFER could not be sent");
                    transfer_failed(&bus, &account_id, &call_id, 0, &e.to_string());
                    return;
                }
            };

            // The peer refused the REFER itself: the transfer never
            // started, and no NOTIFY is coming.
            if let Some(response) = response {
                let status = response.status_code();
                if status.code() >= 300 {
                    warn!(call_id = %call_id, code = status.code(), "the peer refused the transfer");
                    transfer_failed(
                        &bus,
                        &account_id,
                        &call_id,
                        status.code(),
                        response.reason_phrase().unwrap_or_default(),
                    );
                }
            }
        });
        Ok(())
    }

    /// Transfer a call the way a hardware SIP phone does: by typing
    /// the PBX's feature code.
    ///
    /// The transfer key of a phone like the Sipura SPA sends the PBX's
    /// code as DTMF, the user dials the target, and the phone sends
    /// the terminator. The **PBX** does the transfer — there is no
    /// REFER, no consultation and nothing to match on the far side.
    ///
    /// Asterisk's `*2` is the blind transfer code and `*3` the
    /// attended one. Both are dialplan extensions, so what they do
    /// depends on the server's configuration.
    ///
    /// The digits go out one at a time, in order, with a pause
    /// between them: a server that matches the code as a dialplan
    /// pattern needs to see the digits arrive as a sequence.
    pub fn transfer_by_feature_code(
        &self,
        account_id: &str,
        call_id: &str,
        prefix: &str,
        target: &str,
    ) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;

        if !matches!(dialog.state(), DialogState::Confirmed(_, _)) {
            return Err(CallError::Sip("the call is not up yet".to_string()));
        }

        let sequence = feature_code_sequence(prefix, target);
        if target.trim().is_empty() {
            return Err(CallError::BadTarget(target.to_string()));
        }

        let call_id = call_id.to_string();
        self.handle.spawn(async move {
            for digit in sequence.chars() {
                let headers = vec![Header::ContentType(sdp::DTMF_RELAY_CONTENT_TYPE.into())];
                let body = sdp::dtmf_relay_body(&digit.to_string(), DTMF_DURATION_MS);
                if let Err(e) = dialog.info(Some(headers), Some(body)).await {
                    warn!(call_id = %call_id, error = %e, "the feature code could not be sent");
                    return;
                }
                // The server has to see the digits as a sequence, not
                // as one burst.
                tokio::time::sleep(std::time::Duration::from_millis(DTMF_INTERDIGIT_MS)).await;
            }
        });
        Ok(())
    }

    /// Mute or unmute the microphone of a call.
    ///
    /// The flag is an atomic, so this is safe to call from the
    /// interface thread — §6 forbids blocking there, and this does
    /// not block.
    pub fn set_mic_muted(
        &self,
        account_id: &str,
        call_id: &str,
        muted: bool,
    ) -> Result<(), CallError> {
        let media = self.media_of(account_id, call_id)?;
        media.set_mic_muted(muted);
        Ok(())
    }

    /// Mute or unmute the speaker of a call.
    pub fn set_speaker_muted(
        &self,
        account_id: &str,
        call_id: &str,
        muted: bool,
    ) -> Result<(), CallError> {
        let media = self.media_of(account_id, call_id)?;
        media.set_speaker_muted(muted);
        Ok(())
    }

    /// Put a call on hold.
    ///
    /// A hold is a **re-INVITE** whose SDP says `a=sendonly` (RFC 3264
    /// §5): "I will send, I will not receive". The peer answers
    /// `a=recvonly` and stops sending, so the far end goes quiet.
    ///
    /// That is what an attended transfer needs: the original leg goes
    /// on hold, and the user hears the consultation ringing — not the
    /// other party and the ring tone at the same time. The C++ does the
    /// same: `CallController::holdCall` before the consultation is
    /// dialled, `unholdCall` when the transfer is called off.
    ///
    /// The speaker is muted as well, and at once: the peer takes a
    /// moment to stop sending, and a user who is on a consultation
    /// should not hear the other leg in the meantime.
    pub fn hold(&self, account_id: &str, call_id: &str) -> Result<(), CallError> {
        self.set_held(account_id, call_id, true)
    }

    /// Take a call off hold.
    ///
    /// The re-INVITE goes back to `a=sendrecv`, and the speaker comes
    /// back.
    pub fn unhold(&self, account_id: &str, call_id: &str) -> Result<(), CallError> {
        self.set_held(account_id, call_id, false)
    }

    /// Hold a call, or take it off hold.
    fn set_held(&self, account_id: &str, call_id: &str, held: bool) -> Result<(), CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;
        if !matches!(dialog.state(), DialogState::Confirmed(_, _)) {
            return Err(CallError::Sip("the call is not up yet".to_string()));
        }
        let media = session.media(call_id).ok_or(CallError::NoSuchCall)?;

        // The re-offer names the format that was negotiated and nothing
        // else: a hold must not change the codec under the call. The
        // payload type is the one that was negotiated and not the
        // codec's own — a peer may put G.711 on a dynamic type.
        let body = sdp::offer_sdp_one_format(
            &media_address(&session),
            media.local_port(),
            1,
            media.codec(),
            media.payload_type(),
            if held {
                sdp::Direction::SendOnly
            } else {
                sdp::Direction::SendRecv
            },
        );

        // The call goes quiet at once, whatever the peer does, and so
        // does the microphone: a call on hold carries silence and not
        // the user's voice.
        //
        // The hold is a state of its own in the media plane, and not a
        // mute: the flags the user set are not touched, so a
        // microphone the user muted before the hold is still muted
        // when the call comes off it.
        media.set_held(held);

        let call_id = call_id.to_string();
        let media = media.clone();
        let account = session.account.clone();
        // Which way the call was going does not change with the hold.
        let direction = if dialog.role() == TransactionRole::Server {
            Direction::Incoming
        } else {
            Direction::Outgoing
        };
        let bus = self.bus.clone();
        self.handle.spawn(async move {
            let headers = vec![Header::ContentType("application/sdp".into())];
            let response = match dialog.reinvite(Some(headers), Some(body)).await {
                Ok(response) => response,
                Err(e) => {
                    warn!(call_id = %call_id, error = %e, "the hold could not be sent");
                    // The peer is still sending: give the user their
                    // voice back rather than leaving them in silence.
                    media.set_held(false);
                    return;
                }
            };
            if let Some(response) = response {
                let status = response.status_code();
                if status.code() >= 300 {
                    warn!(call_id = %call_id, code = status.code(), "the peer refused the hold");
                    media.set_held(false);
                    return;
                }
            }
            // The event: the interface shows the call as on hold, and
            // the row blinks so that the eye finds it.
            let mut event = CallEvent::new(if held {
                CallEventType::CallOnHold
            } else {
                CallEventType::CallResumed
            });
            event.user = account.user.clone();
            event.call_id = call_id.clone();
            event.call_direction = Some(direction);
            event.call_state = if held { "onhold" } else { "connected" }.to_string();
            tracing::info!(call_id = %call_id, held, "the call was held");
            bus.publish(&account.id, event);
        });
        Ok(())
    }

    /// Set the microphone gain of a call.
    ///
    /// A multiplier: 1.0 is no change, and above 1.0 is a preamp.
    ///
    /// The gain is an atomic, so this is safe to call from the
    /// interface thread — §6 forbids blocking there, and this does
    /// not block. The knob is heard by the *peer*, not by the user.
    pub fn set_mic_gain(
        &self,
        account_id: &str,
        call_id: &str,
        gain: f32,
    ) -> Result<(), CallError> {
        let media = self.media_of(account_id, call_id)?;
        media.set_microphone_gain(gain);
        Ok(())
    }

    /// Set the speaker gain of a call.
    ///
    /// A multiplier: 1.0 is no change, and above 1.0 is the speaker
    /// turned up. This is what the *user* hears.
    pub fn set_speaker_gain(
        &self,
        account_id: &str,
        call_id: &str,
        gain: f32,
    ) -> Result<(), CallError> {
        let media = self.media_of(account_id, call_id)?;
        media.set_speaker_gain(gain);
        Ok(())
    }

    /// What the media of a call is doing.
    pub fn media_status(&self, account_id: &str, call_id: &str) -> Option<MediaStatus> {
        let session = self.sessions.get(account_id)?;
        session.media(call_id).map(|media| media.status())
    }

    /// What the video of a call is doing.
    pub fn video_status(&self, account_id: &str, call_id: &str) -> Option<VideoStatus> {
        let session = self.sessions.get(account_id)?;
        session.video(call_id).map(|video| video.status())
    }

    /// The newest frame the peer sent, if it is one we have not had
    /// yet.
    ///
    /// The interface asks for it once a frame. A frame that is late is
    /// dropped rather than shown: a picture that is a third of a
    /// second late is not the call any more.
    pub fn video_frame(&self, account_id: &str, call_id: &str) -> Option<Arc<VideoFrame>> {
        let session = self.sessions.get(account_id)?;
        session.video(call_id).and_then(|video| video.take_frame())
    }

    /// The media of a call, if it has any.
    fn media_of(&self, account_id: &str, call_id: &str) -> Result<MediaSession, CallError> {
        let session = self
            .sessions
            .get(account_id)
            .ok_or(CallError::NotRegistered)?;
        session.media(call_id).ok_or(CallError::NoSuchCall)
    }
}

/// Answer a call: the media, the SDP, and the `200 OK`.
///
/// The `200 OK` carries the SDP and a NAT-aware Contact.
///
/// The SDP is the **answer** to the offer the peer sent, not a
/// fixed body: RFC 3264 §6 says the answer may only name media
/// formats the offer listed, and a peer that offered only G.711
/// A-law would hang up on a fixed G.711 µ-law answer.
///
/// The port in it is the one the RTP socket is bound to, so the
/// peer's audio arrives somewhere.
///
/// It is a free function and not a method of the call manager, because
/// the **auto answer** answers a call by itself: it has to be exactly
/// the same answer, down to the SDP and the port.
pub fn answer_call(session: &Arc<AccountSession>, call_id: &str) -> Result<(), CallError> {
    let dialog = session.dialog(call_id).ok_or(CallError::NoSuchCall)?;
    let account = session.account.clone();

    let local = session
        .endpoint
        .get_addrs()
        .first()
        .cloned()
        .ok_or_else(|| CallError::Sip("the endpoint has no local address".to_string()))?;

    // The media comes first: the answer has to name the port the
    // RTP socket is bound to.
    let media_config = session.media_config();
    let media = MediaSession::new(&media_config).map_err(|e| CallError::Sip(e.to_string()))?;

    let headers = vec![Header::ContentType("application/sdp".into())];
    let offer = dialog.initial_request().body.clone();

    // The video is answered only when the peer offered it, when the
    // camera is on, and when the codec it offered is one this build
    // speaks. RFC 3264 §6: the answer may only name media the offer
    // listed — and a peer that offered no picture gets no picture,
    // which is the polite way of saying no.
    //
    // A call is not lost because the picture is refused: the audio
    // goes on either way.
    let video_config = session.video_config();
    let video_format = sdp::choose_video_format(&offer, &video_config.codecs);
    let video = if video_config.enabled && video_format.is_some() {
        match VideoSession::new(video_config.clone()) {
            Ok(video) => Some(video),
            Err(e) => {
                warn!(call_id = %call_id, error = %e, "the video could not be prepared");
                None
            }
        }
    } else {
        None
    };

    let address = media_address(session);
    let body = match &video {
        Some(video) => sdp::answer_sdp_with_video(
            &address,
            media.local_port(),
            video.port(),
            &offer,
            &media_config.codecs,
            &video_config.codecs,
        ),
        None => sdp::answer_sdp(
            &offer,
            &address,
            media.local_port(),
            1,
            &media_config.codecs,
        ),
    };

    // The answer settled on one of the formats the offer listed —
    // and the media has to speak that one. Without this the
    // session would keep the first codec of the list and send it
    // under the wrong payload type, and the peer would hear
    // nothing at all.
    if let Some(format) = sdp::choose_format(&offer, &media_config.codecs) {
        if let Some(codec) = Codec::from_payload_type(format.payload_type, Some(&format.encoding)) {
            media.negotiate(codec, format.payload_type);
        }
    }

    // The peer said where its RTP comes from. It is in the offer,
    // and the answer only confirms the codec.
    if let Some((address, port)) = sdp::media_endpoint(&offer) {
        if let Err(e) = media.set_remote(&address, port) {
            warn!(call_id = %call_id, error = %e, "the peer's media address did not resolve");
        }
    }

    // And the same for the video: the peer said where its picture
    // comes from in its own offer, and the answer only confirms the
    // codec.
    if let (Some(video), Some(format)) = (&video, &video_format) {
        video.negotiate(VideoCodec::H264, format.payload_type);
        if let Some(description) = sdp::parse_video(&offer) {
            if let Some(address) = description.address {
                if let Err(e) = video.set_remote(&address, description.port) {
                    warn!(call_id = %call_id, error = %e, "the peer's video address did not resolve");
                }
            }
            // The parameter sets the peer put in its offer. A peer that
            // sends them there has not sent them in the stream, and the
            // decoder cannot read a picture without them (RFC 6184
            // §8.2.2).
            if let Some(sets) = description
                .parameter_sets
                .as_deref()
                .and_then(h264::parameter_sets)
            {
                video.set_parameter_sets(sets);
            }
        }
    }

    session.remember_media(call_id, media);
    if let Some(video) = video {
        session.remember_video(call_id, video);
    }

    dialog
        .accept_with_public_contact(
            &account.user,
            session.public_address.get(),
            &local,
            Some(headers),
            Some(body),
        )
        .map_err(|e| CallError::Sip(e.to_string()))
}

/// Place a call: the offer, the dialog, and the watcher.
///
/// It is a free function and not a method of the call manager,
/// because the **retry** places a call too: a server that refuses the
/// picture with a `501` must not cost the user the call, so the call
/// is placed again without the video — and the retry happens inside
/// the dialog watcher, which has no manager of its own.
///
/// The video is the half that can be refused, so it is the half that
/// decides the shape of the offer: with the camera on, the offer
/// carries an `m=video` line beside the `m=audio` one.
fn place_call_on(
    session: &Arc<AccountSession>,
    bus: &CallBus,
    handle: &tokio::runtime::Handle,
    account_id: &str,
    target: &str,
    video_config: VideoConfig,
) -> Result<String, CallError> {
    let account = session.account.clone();

    let target_uri = normalise_sip_target(target, &account.registrar);
    let callee: Uri = target_uri
        .parse()
        .map_err(|_| CallError::BadTarget(target_uri.clone()))?;
    let caller: Uri = aor_of(&account)
        .parse()
        .map_err(|_| CallError::BadTarget(aor_of(&account)))?;

    let (state_sender, state_receiver) = session.dialog_layer.new_dialog_state_channel();

    // The media comes first: the SDP has to name the port the
    // RTP socket is bound to, and the socket is what binds it.
    let media_config = session.media_config();
    let media = MediaSession::new(&media_config).map_err(|e| CallError::Sip(e.to_string()))?;

    // And the video, for the same reason: the `m=video` line names the
    // port the video socket is bound to. A port that is named but not
    // bound is a port the peer's picture disappears into.
    let with_video = video_config.enabled && !video_config.codecs.is_empty();
    let video = if with_video {
        Some(VideoSession::new(video_config.clone()).map_err(|e| CallError::Sip(e.to_string()))?)
    } else {
        None
    };

    let address = media_address(session);
    let offer = match &video {
        Some(video) => sdp::offer_sdp_with_video(
            &address,
            media.local_port(),
            video.port(),
            1,
            &media_config.codecs,
            &video_config.codecs,
        ),
        None => sdp::offer_sdp(&address, media.local_port(), 1, &media_config.codecs),
    };

    let option = InviteOption {
        caller,
        callee,
        contact: contact_uri(&account, session),
        content_type: Some("application/sdp".to_string()),
        offer: Some(offer),
        // §5.8: a PBX that challenges the INVITE with 401/407 has
        // to be answered with the account's digest. Without a
        // credential the stack treats the challenge as the final
        // response and the call dies before it rings.
        credential: credential_of(&account),
        // The account's own extra headers: the ticket number, the
        // CRM id, the queue. They go on the INVITE and nowhere else
        // — a header that only means something on a call is
        // dropped on the way out, so the REGISTER says nothing
        // about it.
        headers: custom_headers_of(&account, target),
        ..Default::default()
    };

    let runtime = handle.clone();
    let (dialog, _handle) = {
        let _runtime = runtime.enter();
        session
            .dialog_layer
            .do_invite_async(option, state_sender)
            .map_err(|e| CallError::Sip(e.to_string()))?
    };

    let call_id = dialog.id().call_id.clone();
    session.remember(&call_id, dialog);
    session.remember_media(&call_id, media);
    if let Some(video) = video {
        session.remember_video(&call_id, video);
    }
    // What the user dialled. An attended transfer's `Refer-To` has
    // to name the target, and this is the only place that knows it:
    // the dialog's snapshot carries the peer's **Contact**, which is
    // the server's address when the call went through a PBX.
    session.remember_target(&call_id, target_uri.clone());

    let mut event = CallEvent::new(CallEventType::OutgoingCallInitiated);
    event.user = account.user.clone();
    event.call_id = call_id.clone();
    event.call_direction = Some(Direction::Outgoing);
    event.caller = account.user.clone();
    // The C++'s `CallEvent` carries the **URI** of the peer, not
    // its user-part: `Application.cpp` runs `sipUriUserPart()` over
    // `ev.callee` to get the number. The history row needs the
    // full URI (§5.3), and the UI shows the user-part.
    event.callee = target_uri.clone();
    event.call_state = "initiating".to_string();
    bus.publish(account_id, event);

    handle.spawn(watch_dialog(
        session.clone(),
        call_id.clone(),
        Direction::Outgoing,
        account.user.clone(),
        state_receiver,
        bus.clone(),
        video_config,
    ));

    Ok(call_id)
}

/// Whether an incoming call is to be answered by itself, and after
/// how long.
///
/// `None` when it is not: the setting is off, or the header the
/// setting names is not on the INVITE.
fn auto_answer_delay(
    config: &AutoAnswerConfig,
    request: &rsipstack::sip::Request,
) -> Option<std::time::Duration> {
    if !config.enabled {
        return None;
    }
    let headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|header| (header.name().to_string(), header.value().to_string()))
        .collect();
    if !config.header_agrees(&headers) {
        return None;
    }
    Some(std::time::Duration::from_secs(u64::from(config.delay_sec)))
}

/// Whether a call may still be acted on by itself.
///
/// Only the `Early` state may: the call is still ringing. The user may
/// have answered it, or declined it, in the meantime. A call that is
/// answered twice is a call that is broken, and a call that was
/// answered is not one to forward.
fn may_act_while_ringing(state: &DialogState) -> bool {
    matches!(state, DialogState::Early(_, _))
}

/// Answer a call that answers itself.
///
/// It is the same answer the button makes — the media, the SDP, the
/// `200 OK` — and it is made **only if the call is still ringing**:
/// the user may have answered it, or declined it, in the meantime. A
/// call that is answered twice is a call that is broken.
async fn answer_by_itself(session: &Arc<AccountSession>, call_id: &str) {
    let Some(dialog) = session.dialog(call_id) else {
        return;
    };
    if !may_act_while_ringing(&dialog.state()) {
        // The user got there first.
        return;
    }
    match answer_call(session, call_id) {
        Ok(()) => info!(call_id = %call_id, "the call was answered by itself"),
        Err(e) => warn!(
            call_id = %call_id,
            error = %e,
            "the call could not be answered by itself"
        ),
    }
}

/// Forward a call that is ringing, by the account's rule.
///
/// The rule says where the call goes; this is the answer to it. The
/// call has to still be **ringing**: the user may have answered it, or
/// declined it, in the meantime, and a call that was answered is not
/// one to forward.
async fn forward_by_itself(session: &Arc<AccountSession>, call_id: &str, target: &str) {
    let Some(dialog) = session.dialog(call_id) else {
        return;
    };
    if !may_act_while_ringing(&dialog.state()) {
        // The user got there first.
        return;
    }
    match CallManager::redirect_ringing(session, call_id, target) {
        Ok(()) => {
            info!(call_id = %call_id, target = %target, "the call was forwarded by the rule");
            // The call is over **here**: the app is not in it any more,
            // it moved it on. The peer will not say so — a moved call
            // is not a call that was hung up — so the app says so
            // itself, and the history gets the row.
            session.end_the_call(
                call_id,
                TerminatedReason::UasOther(StatusCode::MovedTemporarily),
            );
        }
        Err(e) => warn!(
            call_id = %call_id,
            error = %e,
            "the call could not be forwarded by the rule"
        ),
    }
}

/// Handle an incoming INVITE.
///
/// §5.4: the `180 Ringing` goes out **right away**, before the user
/// has seen anything. A PBX that does not get one aborts with
/// `503`/`480` after its ringing timeout.
pub async fn handle_incoming_invite(
    session: Arc<AccountSession>,
    mut tx: Transaction,
    bus: CallBus,
) -> Result<(), CallError> {
    let account = session.account.clone();
    let request = tx.original.clone();

    // The 100 Trying. rsipstack would send it from the dialog's
    // handler, but the handler only sends it while the dialog is
    // still `Calling` — and the 180 below moves it to `Early` first.
    // Sending it here keeps the order the peer expects.
    tx.send_trying().await.ok();

    let (state_sender, state_receiver) = session.dialog_layer.new_dialog_state_channel();
    // A copy of the sender stays with the session: a call that is
    // **forwarded** is over the moment the `302` goes out, and the
    // session is what says so (`end_the_call`).
    let states = state_sender.clone();

    // The Contact the **dialog** carries from now on — the one on every
    // in-dialog request: the REFER, the BYE, the DTMF `INFO`.
    //
    // rsipstack builds its own from the local socket when the dialog is
    // created without one, and behind a NAT that is a **private**
    // address the peer cannot reach. It is not a cosmetic difference:
    // Asterisk sends the transfer's NOTIFYs (RFC 3515 §3.4) to the
    // Contact of the REFER, so a private Contact means the progress
    // never arrives, the app never learns the transfer worked, and the
    // call never ends. The user's own PBX showed it exactly — the
    // NOTIFYs went to the VPN interface's address instead of the
    // public one the registrar had reported.
    let local_contact = contact_uri(&account, &session);
    let dialog = session
        .dialog_layer
        .get_or_create_server_invite(&tx, state_sender, None, Some(local_contact))
        .map_err(|e| CallError::Sip(e.to_string()))?;

    let call_id = dialog.id().call_id.clone();
    session.remember(&call_id, dialog.clone());
    // The state channel's sender stays with the session: a call that is
    // **forwarded** is over the moment the `302` goes out, and the
    // session is what says so (`end_the_call`).
    session.remember_states(&call_id, states);

    // The INVITE and the transaction of the call, so that a `302
    // Moved Temporarily` can be sent while it is still ringing.
    //
    // The transaction belongs to the handler below, so what is kept is
    // the sender the handler reads — and the INVITE the response is
    // built from.
    session.remember_ringing(&call_id, request.clone(), tx.tu_sender.clone());

    // §5.4 — the 180 Ringing, immediately.
    //
    // The Contact is the public one, the same address the `200 OK`
    // will carry. rsipstack would otherwise put the local socket in
    // it — `0.0.0.0` or a private address — and a peer that takes the
    // Contact from the provisional response would send the BYE to the
    // wrong place.
    let contact = match session.endpoint.get_addrs().first().cloned() {
        Some(local) => Some(vec![crate::inspector::nat_aware_contact(
            &account.user,
            session.public_address.get(),
            &local,
        )]),
        None => None,
    };
    dialog
        .ringing(contact, None)
        .map_err(|e| CallError::Sip(e.to_string()))?;

    // The response only reaches the wire if somebody drives the
    // transaction. This loop is also what answers the ACK and the
    // in-dialog requests.
    let mut handler = dialog.clone();
    tokio::spawn(async move {
        let _ = handler.handle(&mut tx).await;
    });

    let mut event = CallEvent::new(CallEventType::IncomingCall);
    event.user = account.user.clone();
    event.call_id = call_id.clone();
    event.call_direction = Some(Direction::Incoming);
    event.call_state = "ringing".to_string();
    fill_identity(&mut event, &account, &request, &session);
    bus.publish(&account.id, event);

    // The auto answer.
    //
    // The call is answered by itself after the delay the user asked
    // for — and only if the header the setting names agrees. The
    // timer runs on the runtime, not on the interface thread (§3), and
    // the answer is the same answer the button makes.
    if let Some(delay) = auto_answer_delay(&session.auto_answer(), &request) {
        let session = session.clone();
        let call_id = call_id.clone();
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            answer_by_itself(&session, &call_id).await;
        });
    }

    // The forwarding rule.
    //
    // An account can say that everything that comes in goes somewhere
    // else — at once, or after the call has rung for a while. The `302
    // Moved Temporarily` is the way of saying it (RFC 3261 §21.4): the
    // caller is told to try the target instead, and the call is never
    // answered.
    //
    // The timer runs on the runtime, not on the interface thread (§3),
    // the same way the auto answer's timer does — and the forward goes
    // out only while the call is still ringing.
    let rule = session.forward();
    if rule.is_on() {
        let session = session.clone();
        let call_id = call_id.clone();
        tokio::spawn(async move {
            if !rule.delay.is_zero() {
                tokio::time::sleep(rule.delay).await;
            }
            forward_by_itself(&session, &call_id, rule.number()).await;
        });
    }

    tokio::spawn(watch_dialog(
        session.clone(),
        call_id,
        Direction::Incoming,
        account.user.clone(),
        state_receiver,
        bus,
        session.video_config(),
    ));

    Ok(())
}

/// Route an in-dialog request to the dialog it belongs to.
///
/// The BYE, the DTMF `INFO` and a re-INVITE all arrive on the same
/// channel as the initial INVITE; the To tag is what tells them
/// apart.
pub async fn handle_in_dialog_request(
    session: Arc<AccountSession>,
    mut tx: Transaction,
) -> Result<(), CallError> {
    let Some(dialog) = session.dialog_layer.match_dialog(&tx) else {
        warn!("an in-dialog request arrived for a dialog we do not have");
        return Ok(());
    };
    let Dialog::Invite(mut dialog) = dialog else {
        warn!("an in-dialog request arrived for a dialog we cannot drive");
        return Ok(());
    };
    tokio::spawn(async move {
        let _ = dialog.handle(&mut tx).await;
    });
    Ok(())
}

/// The state of one dialog, turned into events.
///
/// This is the only place that reads the dialog's state channel, and
/// it is where the call's lifecycle becomes the canonical event
/// stream.
async fn watch_dialog(
    session: Arc<AccountSession>,
    call_id: String,
    direction: Direction,
    user: String,
    mut states: UnboundedReceiver<DialogState>,
    bus: CallBus,
    video_config: VideoConfig,
) {
    let account_id = session.account.id.clone();
    // The sound settings are the account's own: the session shares them
    // with the registrar, and the codecs the offer named are the ones the
    // answer may pick from.
    let media_config = session.media_config();
    // The runtime this watcher runs on. The retry needs it: the call
    // it places again is watched the same way.
    let runtime = tokio::runtime::Handle::current();
    let mut ended = false;
    let mut answered = false;

    loop {
        // The account can go away under a live call: the user
        // unregisters, or the app is shutting down. The dialog will
        // never be told, because its transport is going down with it —
        // so the token is what ends the call.
        let state = tokio::select! {
            state = states.recv() => match state {
                Some(state) => state,
                None => break,
            },
            _ = session.token.cancelled() => break,
        };

        match state {
            DialogState::Early(_, response) => {
                // For an outgoing call this is the peer's 180. For an
                // incoming one it is our own — the user already knows.
                if direction == Direction::Outgoing
                    && matches!(
                        response.status_code,
                        StatusCode::Ringing | StatusCode::SessionProgress
                    )
                {
                    let mut event = CallEvent::new(CallEventType::OutgoingCallRinging);
                    event.user = user.clone();
                    event.call_id = call_id.clone();
                    event.call_direction = Some(direction);
                    event.call_state = "ringing".to_string();
                    event.sip_code = response.status_code.code() as i32;
                    // Whether the peer is sending any audio yet. A `180
                    // Ringing` without an SDP is the ordinary case, and
                    // there is nothing to hear — so the softphone makes
                    // its own ringback for it.
                    event.has_early_media =
                        !response.body.iter().all(|byte| byte.is_ascii_whitespace());
                    bus.publish(&account_id, event);
                }
            }
            DialogState::Confirmed(_, response) => {
                // The dialog says "confirmed" again after every
                // in-dialog request — the DTMF `INFO`, the transfer's
                // `NOTIFY`. The call is still the same call, and it is
                // answered once.
                if answered {
                    continue;
                }
                answered = true;

                // The peer's answer is where its RTP comes from and
                // which codec it chose. For an incoming call the offer
                // already said, and the answer confirmed the codec.
                if direction == Direction::Outgoing {
                    if let Some(media) = session.media(&call_id) {
                        match sdp::parse_answer(&response.body, &media_config.codecs) {
                            Some(answer) => {
                                media.negotiate(answer.codec, answer.payload_type);
                                if let Err(e) = media.set_remote(&answer.address, answer.port) {
                                    warn!(
                                        call_id = %call_id,
                                        error = %e,
                                        "the peer's media address did not resolve"
                                    );
                                }
                            }
                            None => {
                                warn!(
                                    call_id = %call_id,
                                    "the peer answered with media this build does not speak"
                                );
                            }
                        }
                    }

                    // And the same for the video. A peer that answered
                    // without an `m=video` line has refused the
                    // picture (RFC 3264 §6) — the call goes on without
                    // it, and the video is let go of.
                    if let Some(video) = session.video(&call_id) {
                        match sdp::parse_video(&response.body) {
                            Some(description) => {
                                video.negotiate(VideoCodec::H264, description.payload_type);
                                if let Some(address) = description.address {
                                    if let Err(e) = video.set_remote(&address, description.port) {
                                        warn!(
                                            call_id = %call_id,
                                            error = %e,
                                            "the peer's video address did not resolve"
                                        );
                                    }
                                }
                                // The parameter sets the peer put in its
                                // answer. A peer that sends them there
                                // has not sent them in the stream, and the
                                // decoder cannot read a picture without
                                // them (RFC 6184 §8.2.2).
                                if let Some(sets) = description
                                    .parameter_sets
                                    .as_deref()
                                    .and_then(h264::parameter_sets)
                                {
                                    video.set_parameter_sets(sets);
                                }
                            }
                            None => {
                                info!(
                                    call_id = %call_id,
                                    "the peer answered without the picture; the call goes on without it"
                                );
                                session.forget_video(&call_id);
                            }
                        }
                    }
                }

                // The audio starts here, on the runtime — never on the
                // interface thread (§6).
                if let Some(media) = session.media(&call_id) {
                    media.start(&media_config);
                }

                // And the video. The camera is opened here, on the
                // runtime, for the same reason.
                if let Some(video) = session.video(&call_id) {
                    if let Err(e) = video.start() {
                        // A machine with no camera is not a failed
                        // call: the audio goes on, and the status says
                        // why there is no picture.
                        warn!(call_id = %call_id, error = %e, "the video could not be started");
                    }
                }

                let mut event = CallEvent::new(CallEventType::CallAnswered);
                event.user = user.clone();
                event.call_id = call_id.clone();
                event.call_direction = Some(direction);
                event.call_state = "connected".to_string();
                bus.publish(&account_id, event);
            }
            DialogState::Info(_, request, handle) => {
                // A DTMF digit. The INFO has to be answered, or the
                // transaction hangs.
                if let Some(digit) = dtmf_digit(&request) {
                    let mut event = CallEvent::new(CallEventType::DtmfReceived);
                    event.user = user.clone();
                    event.call_id = call_id.clone();
                    event.call_direction = Some(direction);
                    event.digit = digit;
                    bus.publish(&account_id, event);
                }
                handle.respond(StatusCode::OK, None, None).await.ok();
            }
            DialogState::Notify(_, request, handle) => {
                // The transfer's progress (RFC 3515 §3.4). The NOTIFY
                // has to be answered, or the peer's transaction hangs.
                let update = refer_progress(&request);
                handle.respond(StatusCode::OK, None, None).await.ok();

                let Some(update) = update else {
                    continue;
                };

                let mut event = CallEvent::new(CallEventType::TransferProgress);
                event.user = user.clone();
                event.call_id = call_id.clone();
                event.call_direction = Some(direction);
                event.transfer_progress = Some(update.progress);
                event.transfer_code = update.code as i32;
                event.transfer_reason = update.reason.clone();
                bus.publish(&account_id, event);

                if update.progress == TransferProgress::Answered {
                    // The transfer worked. The original leg has to go:
                    // the user is still connected to the old peer
                    // otherwise (§5.6).
                    release_legs(&session, &call_id);
                } else {
                    // The transfer is over either way — a failure ends
                    // it too, and the consultation mapping is stale
                    // from here on. The consultation itself stays up:
                    // the user may want to try again.
                    session.take_consultation(&call_id);
                }
            }
            DialogState::Refer(_, _, handle) => {
                // The peer is transferring the call **to us**. This
                // build does not take part in a transfer it is given,
                // and saying so is the honest answer: the transaction
                // has to be closed either way.
                warn!(call_id = %call_id, "the peer sent a REFER; this build does not take part in it");
                handle
                    .respond(StatusCode::NotImplemented, None, None)
                    .await
                    .ok();
            }
            DialogState::Terminated(id, reason) => {
                // The media goes first: the sound card is closed and
                // the RTP threads stop before the call is forgotten.
                session.forget_media(&call_id);
                session.forget_video(&call_id);

                let (code, cause) = terminated_code(&reason);

                // The 501 rule.
                //
                // A server that does not want the picture says so with
                // a `501 Not Implemented`, and the call must not be
                // lost over it: the video goes, and the call is placed
                // again without it. A user who turned the camera on
                // dialled a person, not a video codec.
                //
                // The retry happens here, in the watcher, because this
                // is where the refusal arrives.
                let refused_the_video =
                    code == 501 && direction == Direction::Outgoing && video_config.enabled;
                if refused_the_video {
                    if let Some(target) = session.target_of(&call_id) {
                        let mut retry = video_config.clone();
                        retry.enabled = false;
                        info!(
                            call_id = %call_id,
                            target = %target,
                            "the peer refused the picture; the call is placed again without it"
                        );
                        if let Err(e) =
                            place_call_on(&session, &bus, &runtime, &account_id, &target, retry)
                        {
                            warn!(
                                call_id = %call_id,
                                error = %e,
                                "the call could not be placed again without the picture"
                            );
                        }
                    }
                }

                let mut event = CallEvent::new(CallEventType::CallEnded);
                event.user = user.clone();
                event.call_id = call_id.clone();
                event.call_direction = Some(direction);
                event.call_state = "ended".to_string();
                event.sip_code = code as i32;
                event.hangup_cause = cause;
                bus.publish(&account_id, event);
                ended = true;

                // The dialog has to leave the registry, or it leaks.
                session.forget(&call_id);
                session.dialog_layer.remove_dialog(&id);
                break;
            }
            _ => {}
        }
    }

    if !ended {
        // The call was cut short — the account went away under it.
        // The media goes with it: a call that keeps the microphone
        // open is a call the next one cannot use the device for.
        session.forget_media(&call_id);
        session.forget(&call_id);

        let mut event = CallEvent::new(CallEventType::CallEnded);
        event.user = user.clone();
        event.call_id = call_id.clone();
        event.call_direction = Some(direction);
        event.call_state = "ended".to_string();
        event.hangup_cause = "the account was unregistered".to_string();
        bus.publish(&account_id, event);
    }
}

/// Say that a transfer failed, on the call it was started from.
///
/// The user has to be told: the banner would otherwise sit on
/// "Transferring…" for ever, because a REFER that never went out
/// never produces a NOTIFY either.
fn transfer_failed(bus: &CallBus, account_id: &str, call_id: &str, code: u16, reason: &str) {
    let mut event = CallEvent::new(CallEventType::TransferProgress);
    event.call_id = call_id.to_string();
    event.transfer_progress = Some(TransferProgress::Failed);
    event.transfer_code = code as i32;
    event.transfer_reason = reason.to_string();
    bus.publish(account_id, event);
}

/// Release the legs of a transfer that worked.
///
/// The original leg goes because the user is still connected to the
/// old peer otherwise (§5.6), and the banner would say "Transferred"
/// while the old peer is still on the line.
///
/// The consultation leg goes with it: it is **our** leg, and a leg
/// left up holds the microphone for a call the user has already
/// left.
fn release_legs(session: &AccountSession, call_id: &str) {
    let consultation = session.take_consultation(call_id);
    for leg in [Some(call_id.to_string()), consultation]
        .into_iter()
        .flatten()
    {
        let Some(dialog) = session.dialog(&leg) else {
            continue;
        };
        let leg_id = leg.clone();
        tokio::spawn(async move {
            if let Err(e) = dialog.hangup().await {
                warn!(call_id = %leg_id, error = %e, "the leg could not be released");
            }
        });
    }
}

/// The digit in an `INFO` request, if it carries one.
fn dtmf_digit(request: &rsipstack::sip::Request) -> Option<String> {
    let content_type = request.headers.iter().find_map(|h| match h {
        Header::ContentType(value) => Some(value.value()),
        _ => None,
    });

    // rsipstack's own parser knows the content type and the RFC 4733
    // event code.
    let code = parse_info_dtmf(content_type, &request.body)?;

    if let Some((digit, _)) = sdp::parse_dtmf_relay(&request.body) {
        if !digit.is_empty() {
            return Some(digit);
        }
    }
    Some(sdp::digit_from_event_code(code).to_string())
}

/// The SIP status and the reason for a terminated dialog.
fn terminated_code(reason: &TerminatedReason) -> (u16, String) {
    match reason {
        TerminatedReason::Timeout => (408, "Timeout".to_string()),
        TerminatedReason::UacCancel => (487, "Request Terminated".to_string()),
        TerminatedReason::UacBye | TerminatedReason::UasBye => (200, "OK".to_string()),
        TerminatedReason::UacBusy | TerminatedReason::UasBusy => (486, "Busy Here".to_string()),
        TerminatedReason::UasDecline => (603, "Decline".to_string()),
        TerminatedReason::ProxyError(code) => (code.code(), code.to_string()),
        TerminatedReason::ProxyAuthRequired => (401, "Unauthorized".to_string()),
        TerminatedReason::UacOther(code) | TerminatedReason::UasOther(code) => {
            (code.code(), code.to_string())
        }
    }
}

/// The account's address of record: `sip:user@host`.
///
/// The host is the account's domain when it has one, and the
/// registrar's host otherwise.
///
/// There is **no port** in it: this is the account's own identity — the
/// `From` of its calls — and an address of record is a name, not a
/// destination. The port lives in the registrar, where the requests
/// actually go.
pub fn aor_of(account: &Account) -> String {
    let host = if account.domain.trim().is_empty() {
        split_host_port(&account.registrar).0
    } else {
        account.domain.trim().to_string()
    };
    format!("sip:{}@{}", account.user.trim(), host)
}

/// The address of record of **another** extension on the same server.
///
/// The Busy Lamp Field watches other people's extensions, and they are
/// on the server this account is registered with — the registrar.
///
/// The **port** is in there, and it has to be: a registrar on
/// `193.178.169.164:5161` is not on `193.178.169.164:5060`, and a
/// request that goes to the wrong port never comes back. This is the
/// same string the call path builds — `normalise_sip_target` — so the
/// two cannot drift apart.
pub fn aor_for(user: &str, account: &Account) -> String {
    normalise_sip_target(user, &account.registrar)
}

/// The extra headers this account puts on its calls.
///
/// The list is the account's own, and the values are resolved against
/// the call that is going out: the same account dials different
/// numbers, and a header that has to be the same every time is not
/// worth having.
///
/// `target` is what the user dialled — the number as it was typed,
/// before it became a URI.
///
/// `None` when the account has no headers at all, so a request goes
/// out exactly as it did before the account had any.
fn custom_headers_of(account: &Account, target: &str) -> Option<Vec<Header>> {
    if account.custom_headers.is_empty() {
        return None;
    }

    // The app puts no display name on its `From`, so the name the call
    // goes out under is the account's user part. That is what `$callerid`
    // resolves to — for an outgoing call the caller is us.
    let vars = HeaderVars {
        caller_id: account.user.clone(),
        called: target.trim().to_string(),
        user: account.user.clone(),
        account: account.label.clone(),
    };

    let built = custom_headers::build(&account.custom_headers, &vars);
    if built.is_empty() {
        // Every header had a name that is not a header name. Say so:
        // the user asked for something and got nothing.
        warn!(
            account = %account.label,
            "every custom header of this account has a name that is not a header name; \
             none of them went out"
        );
        return None;
    }

    // The names only: a value can carry a ticket number or a name, and
    // the log is not the place for it.
    let names = built
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    info!(account = %account.label, headers = %names, "the call goes out with its own headers");

    Some(
        built
            .into_iter()
            .map(|(name, value)| Header::Other(name, value))
            .collect(),
    )
}

/// The digest credential of an account.
///
/// §5.8: the realm defaults to the registrar host. The registrar
/// answers the REGISTER with it, and a PBX that challenges an INVITE
/// with 401 or 407 is answered with the same one — a stack that has
/// no credential treats the challenge as the final response and the
/// call never rings.
///
/// The realm here is what we *expect*; the digest itself is computed
/// over the realm the server names in its challenge, which is what
/// RFC 7616 requires.
pub fn credential_of(account: &Account) -> Option<Credential> {
    if account.user.trim().is_empty() {
        return None;
    }
    Some(Credential {
        username: account.user.clone(),
        password: account.password.clone(),
        realm: Some(split_host_port(&account.registrar).0),
        auth_username: None,
    })
}

/// The Contact URI for an account.
///
/// The public address wins when the registrar reported one — it is the
/// address the peer has to use to reach us. Otherwise the local
/// address is used, which is right when there is no NAT.
pub(crate) fn contact_uri(account: &Account, session: &AccountSession) -> Uri {
    let local = session
        .endpoint
        .get_addrs()
        .first()
        .map(|addr| addr.addr.clone());
    let host_with_port = session.public_address.get().or(local).unwrap_or_default();

    Uri {
        scheme: Some(Scheme::Sip),
        auth: Some(Auth {
            user: account.user.clone(),
            password: None,
        }),
        host_with_port,
        params: vec![],
        headers: vec![],
    }
}

/// The address to put in the SDP.
fn media_address(session: &AccountSession) -> String {
    if let Some(address) = session.public_address.get() {
        return address.host.to_string();
    }
    if let Some(addr) = session.endpoint.get_addrs().first() {
        return addr.addr.host.to_string();
    }
    "127.0.0.1".to_string()
}

/// Fill the identity fields of an incoming call's event.
///
/// §5.2 and §5.3: the caller's name and the number the remote party
/// actually dialled. The Request-URI is the DID/DND case — the PBX
/// forwards `sip:6666@host` to our AOR — and it is the only way to
/// tell `6666` from `104`.
fn fill_identity(
    event: &mut CallEvent,
    account: &Account,
    request: &rsipstack::sip::Request,
    session: &AccountSession,
) {
    let profile = account.profile();

    let from = request.from_header().ok().and_then(|f| f.typed().ok());
    let caller_uri = from.as_ref().map(|f| f.uri.to_string()).unwrap_or_default();
    let display_name = from.as_ref().and_then(|f| f.display_name.clone());

    let to = request.to_header().ok().and_then(|t| t.typed().ok());
    let callee_uri = to.as_ref().map(|t| t.uri.to_string()).unwrap_or_default();

    // The Request-URI, as it came in.
    let request_uri = request.uri.to_string();

    // The headers the account allows, and the two identity headers
    // that are needed to resolve the caller at all.
    let mut captured = qsoftphone_core::model::account::HeaderMap::new();
    for header in request.headers.iter() {
        let name = header.name().to_string();
        let value = header.value().to_string();
        captured.insert(name, value);
    }
    let allowed = profile.filter_headers(&captured);

    // The peer's URI, as the C++'s `CallEvent` carries it — the
    // history row wants the full URI and derives the number from it.
    event.caller = caller_uri.clone();
    event.callee = callee_uri.clone();
    event.headers = allowed.clone();
    event.caller_id = identity::resolve_caller_display_name(
        &profile,
        &allowed,
        &caller_uri,
        display_name.as_deref(),
        None,
    );
    event.dialed_number =
        identity::resolve_dialed_number(&profile, &allowed, Some(&request_uri), &callee_uri);

    let _ = session;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use rsipstack::sip::Transport;

    use crate::inspector::PublicAddress;

    #[test]
    fn the_aor_uses_the_domain_when_there_is_one() {
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        assert_eq!(aor_of(&account), "sip:104@sip.example.com");
        account.domain = "pbx.example.com".to_string();
        assert_eq!(aor_of(&account), "sip:104@pbx.example.com");
    }

    #[test]
    fn the_watched_extension_is_reached_on_the_registrars_port() {
        // The registrar is on a port of its own, and a SUBSCRIBE that
        // goes to :5060 never comes back.
        let account = Account::new("Office", "193.178.169.164:5161", "104", "pw", "udp");
        assert_eq!(
            aor_for("105", &account),
            "sip:105@193.178.169.164:5161",
            "the watched extension lost the port"
        );
    }

    #[test]
    fn a_terminated_dialog_reports_the_status_the_cpp_would() {
        // §5.5: an established call that is hung up is 200 OK.
        assert_eq!(terminated_code(&TerminatedReason::UacBye).0, 200);
        assert_eq!(terminated_code(&TerminatedReason::UasBye).0, 200);
        // A cancelled outgoing call is 487.
        assert_eq!(terminated_code(&TerminatedReason::UacCancel).0, 487);
        // A declined incoming call is 603.
        assert_eq!(terminated_code(&TerminatedReason::UasDecline).0, 603);
        // A busy peer is 486.
        assert_eq!(terminated_code(&TerminatedReason::UacBusy).0, 486);
    }

    #[test]
    fn a_forced_status_code_is_never_produced() {
        // Every termination maps to a status the stack itself would
        // have picked; nothing here forces 603 onto a normal call.
        for reason in [
            TerminatedReason::UacBye,
            TerminatedReason::UasBye,
            TerminatedReason::UacCancel,
            TerminatedReason::UasDecline,
            TerminatedReason::UacBusy,
            TerminatedReason::UasBusy,
            TerminatedReason::Timeout,
        ] {
            let (code, cause) = terminated_code(&reason);
            assert!(code >= 200, "{reason:?} -> {code} {cause}");
        }
    }

    /// An INVITE with the given headers.
    ///
    /// The header the setting names is an **untyped** one, and
    /// rsipstack keeps an unknown header as it arrived — so the test
    /// builds it the way the wire carries it.
    fn an_invite_with(headers: &[(&str, &str)]) -> rsipstack::sip::Request {
        let mut request = rsipstack::sip::Request {
            method: rsipstack::sip::Method::Invite,
            uri: rsipstack::sip::Uri::try_from("sip:104@example.com").expect("uri"),
            version: rsipstack::sip::Version::V2,
            headers: rsipstack::sip::Headers::default(),
            body: Vec::new(),
        };
        for (name, value) in headers {
            request
                .headers
                .push(Header::Other(name.to_string(), value.to_string()));
        }
        request
    }

    #[test]
    fn the_auto_answer_is_off_until_the_user_turns_it_on() {
        let config = AutoAnswerConfig::default();
        let request = an_invite_with(&[]);
        assert!(
            auto_answer_delay(&config, &request).is_none(),
            "the call must not be answered while the setting is off"
        );
    }

    #[test]
    fn the_header_decides_whether_the_call_is_answered() {
        let config = AutoAnswerConfig {
            enabled: true,
            header: "X-Auto-Answer".to_string(),
            ..AutoAnswerConfig::default()
        };

        // The header is not on the INVITE: the call rings.
        let without = an_invite_with(&[("X-Other", "agent-3")]);
        assert!(
            auto_answer_delay(&config, &without).is_none(),
            "a call without the header must not be answered by itself"
        );

        // The header is on it: the call is answered.
        let with = an_invite_with(&[("X-Auto-Answer", "agent-3")]);
        assert!(
            auto_answer_delay(&config, &with).is_some(),
            "a call with the header must be answered by itself"
        );

        // The name is matched without regard to case.
        let lower = an_invite_with(&[("x-auto-answer", "agent-3")]);
        assert!(
            auto_answer_delay(&config, &lower).is_some(),
            "the header name must not depend on its case"
        );
    }

    #[test]
    fn the_timer_is_the_delay_the_user_asked_for() {
        let config = AutoAnswerConfig {
            enabled: true,
            delay_sec: 7,
            ..AutoAnswerConfig::default()
        };
        let request = an_invite_with(&[]);
        let delay = auto_answer_delay(&config, &request).expect("the call is answered");
        assert_eq!(delay, Duration::from_secs(7));

        // And no timer at all when the delay is zero: the call is
        // answered at once.
        let at_once = AutoAnswerConfig {
            enabled: true,
            ..AutoAnswerConfig::default()
        };
        let delay = auto_answer_delay(&at_once, &request).expect("the call is answered");
        assert_eq!(delay, Duration::from_secs(0));
    }

    #[test]
    fn a_call_that_is_no_longer_ringing_is_not_acted_on() {
        // The user answered it first — or declined it. Either way the
        // auto answer and the forward must keep their hands off it.
        let id = rsipstack::dialog::DialogId {
            call_id: "call-1@example.com".to_string(),
            local_tag: "local".to_string(),
            remote_tag: "remote".to_string(),
        };
        let response = rsipstack::sip::Response::default();

        assert!(
            may_act_while_ringing(&DialogState::Early(id.clone(), response.clone())),
            "a call that is still ringing may be acted on by itself"
        );
        assert!(
            !may_act_while_ringing(&DialogState::Confirmed(id.clone(), response.clone())),
            "a call that is already up must not be acted on again"
        );
        assert!(
            !may_act_while_ringing(&DialogState::Terminated(
                id,
                rsipstack::dialog::dialog::TerminatedReason::UasDecline
            )),
            "a call that was declined must not be acted on"
        );
    }

    /// A session with an endpoint, for the tests that need one.
    async fn a_session() -> Arc<AccountSession> {
        let token = rsipstack::platform::CancellationToken::new();
        let endpoint = crate::build_endpoint(Transport::Udp, 0, token, None)
            .await
            .expect("endpoint");
        let account = Account::new("Office", "example.com", "104", "pw", "udp");
        let registry = SessionRegistry::new();
        AccountSession::new(
            account,
            endpoint,
            PublicAddress::default(),
            registry.media_config_handle(),
            registry.video_config_handle(),
            registry.auto_answer_handle(),
        )
    }

    #[tokio::test]
    async fn a_call_ends_when_the_account_is_unregistered() {
        // The user unregisters in the middle of a call. The dialog will
        // never be told — its transport is going down with it — so the
        // account's token is what ends the call.
        //
        // What matters is that the call *ends*: it must not stay on the
        // screen, and its sound card must be released. A call that keeps
        // the microphone open is a call the next one cannot use the
        // device for.
        let session = a_session().await;

        let media = MediaSession::new(&MediaConfig::default()).expect("media");
        // The transport, not the sound card: the test must not open a
        // microphone on the machine it runs on.
        media.start_transport();
        assert!(media.is_running(), "the media is not running");
        session.remember_media("call-1", media.clone());

        let (bus, mut updates) = CallBus::new();
        let (_tx, states) = tokio::sync::mpsc::unbounded_channel();

        let watcher = tokio::spawn(watch_dialog(
            session.clone(),
            "call-1".to_string(),
            Direction::Outgoing,
            "104".to_string(),
            states,
            bus,
            VideoConfig::default(),
        ));

        // The account goes away.
        session.close();

        // The call ends, and the interface is told.
        let update = tokio::time::timeout(Duration::from_secs(5), updates.recv())
            .await
            .expect("the call never ended")
            .expect("the bus closed");
        assert_eq!(update.event.call_id, "call-1");
        assert_eq!(update.event.event_type, CallEventType::CallEnded);

        // And its sound card is released.
        assert!(!media.is_running(), "the media is still running");
        assert!(
            session.media("call-1").is_none(),
            "the media was left on the account"
        );

        watcher.await.expect("the watcher panicked");
    }
}
