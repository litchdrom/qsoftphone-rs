//! The egui shell.
//!
//! M0 scope: the window, the account list and the account editor.
//! M1 adds the registration state. M2 adds the dialer, the call panel
//! and the incoming-call modal.
//!
//! Note the egui 0.37 API: `eframe::App` is driven by `App::ui`,
//! which hands over a root `Ui` rather than a `Context`, and the
//! panel types are unified into `egui::Panel`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use eframe::egui;
use qsoftphone_core::config::{AppConfig, AutoAnswerConfig};
use qsoftphone_core::model::account::{Account, BlfEntry, now_ms};
use qsoftphone_core::model::call_event::{CallEventType, Direction};
use qsoftphone_core::model::history::{
    CallRecord, CallResult, Direction as HistoryDirection, LocalTime, classify_result,
    format_duration, history_direction,
};
use qsoftphone_core::model::message::{Conversation, MessageDirection, TextMessage};
use qsoftphone_core::model::status::{
    EnterTrigger, HttpMethod, StatusAction, StatusDefinition, StatusHook,
};
use qsoftphone_core::paths::AppPaths;
use qsoftphone_core::sip::blf::BlfState;
use qsoftphone_core::sip::custom_headers::is_valid_name;
use qsoftphone_core::sip::refer::TransferProgress;
use qsoftphone_core::sip::summary::WaitingMessages;
use qsoftphone_core::sip::uri::sip_uri_user_part;
use qsoftphone_core::storage::{AccountStore, Db};
use qsoftphone_core::wake::Wake;
use qsoftphone_media::{Codec, DeviceInfo};
use qsoftphone_sip::{
    CallBus, CallManager, ForwardRule, RegistrationManager, RegistrationState, SessionRegistry,
};

use crate::action::{self, ActionReport};
use crate::callbar::{CallBar, CallBarAction, CallBarView};
use crate::history::{HistoryService, HistoryUpdate};
use crate::messages::{MessageService, MessageUpdate};
use crate::picker::{Picked, Picker, Target};
use crate::tray::{Tray, TrayAction, TrayState};

/// The application state.
pub struct QSoftphoneApp {
    paths: AppPaths,
    /// The database, shared with the history worker (§6: the history
    /// is read and written on the runtime, never on the UI thread).
    db: Arc<Db>,
    config: AppConfig,
    /// Handle to the tokio runtime the SIP stack runs on. Kept so
    /// the runtime is not dropped while the window is open, and used
    /// for the work that must not happen on the interface thread
    /// (§3): reading the sound card's devices and playing the test
    /// sound.
    runtime: tokio::runtime::Handle,
    /// The registrations, and the state each one is in.
    registrations: RegistrationManager,
    /// The calls, and the state each one is in.
    calls: CallManager,
    /// The Busy Lamp Field: the lamps that say whether the extensions
    /// this account watches are free, busy or ringing.
    blf: qsoftphone_sip::BlfManager,
    /// The sessions, by account id.
    ///
    /// The registry the registrar and the call layer share. The app
    /// keeps a handle on it so that a setting which has to reach the
    /// **live** session — the forwarding rule — can be pushed into it
    /// the moment the user presses Save, instead of waiting for the
    /// next registration.
    sessions: SessionRegistry,
    /// The tray icon, when the system has one.
    ///
    /// It is `None` when the icon could not be made — and then the
    /// window's close button ends the app, because an app that hides
    /// itself and cannot be found again is worse than one that quits.
    tray: Option<Tray>,
    /// Whether the window is hidden — in the tray.
    ///
    /// The app keeps working while it is: it stays registered, the
    /// lamps keep their state, and the calls still come in. A call that
    /// comes in brings the window back.
    hidden: bool,
    /// The small window that says who is calling.
    ///
    /// It is for the app in the tray: when the window is on the
    /// screen, the call page says who is calling already. Answering in
    /// the bar brings the window back — the user is going to talk, and
    /// the call page is where the talk happens.
    call_bar: CallBar,
    /// The call the user has already acted on in the bar.
    ///
    /// The bar does not come back for it: the user has said what they
    /// want — answered it, turned it down, or told the bar to leave it
    /// alone — and a bar that keeps coming back is a bar nobody can get
    /// rid of. The call ends by itself, and the next call may be said
    /// again.
    call_bar_acted: Option<String>,
    /// The app is on its way out.
    ///
    /// The close button hides the window; this is what tells the two
    /// apart.
    quitting: bool,
    /// The history, and the rows it last answered with.
    history: HistoryService,
    /// The history rows the UI shows.
    history_rows: Vec<CallRecord>,
    /// What the history search box holds.
    history_query: String,
    /// The direction the history is filtered by; `None` is all of them.
    history_direction: Option<HistoryDirection>,
    /// The history row that is expanded.
    history_expanded: Option<i64>,
    /// The text messages: the SIP layer, and the SQLite side of them.
    message_manager: qsoftphone_sip::MessageManager,
    message_service: MessageService,
    /// The conversations the interface shows, the newest first.
    message_conversations: Vec<Conversation>,
    /// The messages of the open conversation.
    message_lines: Vec<TextMessage>,
    /// How many messages nobody has read.
    message_unread: i64,
    /// The conversation that is open — the number it is with.
    message_peer: Option<String>,
    /// What the composer holds.
    message_text: String,
    /// The number a new conversation is written to.
    message_to: String,
    /// What the server says is waiting, per account.
    ///
    /// This is the SIP SIMPLE half of the messages: the
    /// `message-summary` subscription (RFC 3428 §4) and the
    /// `Messages-Waiting` header (RFC 3840). It says that something is
    /// waiting without the user having to look at the Messages page.
    message_waiting: HashMap<String, WaitingMessages>,
    /// What the UI shows about each call, keyed by SIP Call-ID.
    call_views: HashMap<String, CallView>,
    /// The calls in the order they arrived.
    ///
    /// The map above is a lookup; this is the list the UI shows.
    call_order: Vec<String>,
    /// The call the call panel is showing.
    active_call_id: Option<String>,
    /// What the user is doing with a transfer (§5.6).
    transfer: TransferState,
    /// Which page the middle panel shows.
    view: View,
    /// The number the dialer has.
    dial_number: String,
    states: HashMap<String, RegistrationState>,
    accounts: Vec<Account>,
    /// Index into `accounts` of the selected row.
    selected: Option<usize>,
    /// The form for creating a *new* account.
    ///
    /// It is a separate draft from the editor on purpose: with one
    /// shared draft, typing a new account silently changed what
    /// "save" would write to the selected one.
    new_account: Draft,
    /// What the user asked the "Add another account" form to do.
    ///
    /// The **+ Add** button in the left panel opens it, and a
    /// successful add closes it again: a form that stays open after
    /// the account is saved is a form that gets the same account
    /// saved twice.
    add_account_form: AddAccountForm,
    /// How many frames the page is to keep the form for another
    /// account in view.
    ///
    /// The form is opened by the **+ Add** button, and the page scrolls
    /// to it — but the page grows while it settles, because the
    /// account's own group opens at the same time, and the form moves
    /// down with it. So the scroll is asked for again for a while
    /// after: otherwise the button that says "add" opens a form whose
    /// own **Add** button is below the fold.
    add_form_scroll: u32,
    /// The draft of each account, by account id.
    ///
    /// Every account is edited in its own group on the account page,
    /// and two of them can be open at the same time — so each has its
    /// own draft, and a form left half-typed in one is never written
    /// to another.
    edit_accounts: HashMap<String, Draft>,
    /// The accounts whose group is open, by account id.
    ///
    /// The account page shows every account in a group of its own. The
    /// account the user is working on is open; the others are folded
    /// away to their title, and they keep all their fields — a folded
    /// group is a group that can be unfolded, not an account that has
    /// been taken away.
    ///
    /// There is one open group as a rule, and the arrow may open a
    /// second one: the user asked for that one, and the app does not
    /// take it away.
    open_groups: HashSet<String>,
    status: String,
    /// The theme is applied once, on the first frame.
    theme_applied: bool,
    /// Whether the first frame has been drawn — the startup timing.
    first_frame_drawn: bool,
    /// The audio devices of this machine.
    ///
    /// They are read on the runtime (§3): opening a device is a slow
    /// operation, and the interface thread must not wait for it.
    devices: Vec<DeviceInfo>,
    /// Whether the devices have been read yet.
    devices_loaded: bool,
    /// The cameras of this machine.
    ///
    /// They are read on the runtime, like the sound card's devices:
    /// asking the system what cameras it has is a slow operation, and
    /// the interface thread must not wait for it (§3).
    cameras: Vec<qsoftphone_media::CameraDevice>,
    /// Whether the cameras have been read yet.
    cameras_loaded: bool,
    /// The picture of the call that is up.
    ///
    /// The frame comes off the video stream as an I420 picture, is
    /// turned into RGBA, and is put into this texture. The texture is
    /// kept between the frames: a new one every frame would make the
    /// graphics card do the work of uploading a picture that has not
    /// changed.
    video_texture: Option<egui::TextureHandle>,
    /// Whether this is a remote session.
    ///
    /// It cannot change while the app runs, so it is read once at
    /// startup. A remote session redirects the playback but not the
    /// microphone, and the switch for the microphone is on the
    /// **client** — so the user has to be told where to look.
    remote_session: bool,
    /// What the test sound is doing.
    sound_test: SoundTest,
    /// What the echo test is doing.
    echo_test: EchoTest,
    /// When the echo test started.
    ///
    /// The test opens the sound card on another thread. If the card
    /// never answers, the button would sit at "Listening…" for ever,
    /// which looks like a frozen app — so the test is given up on.
    echo_started: Option<std::time::Instant>,
    /// The live level of the microphone, from 0 to 1.
    ///
    /// It is the loudest sample of the last capture callback, and it is
    /// what the level meter shows. A microphone that never moves it is
    /// a microphone that is not working.
    echo_level: f32,
    /// The loudest the microphone has been during this test.
    echo_peak: f32,
    /// Where the live level arrives.
    echo_levels: Option<std::sync::mpsc::Receiver<f32>>,
    /// The results of the background media work.
    media_updates: Receiver<MediaUpdate>,
    /// The way back to the runtime that does the work.
    media_updates_tx: Sender<MediaUpdate>,
    /// What the background actions have to say.
    ///
    /// A script and an HTTP query run on a thread of their own (§3):
    /// the interface thread never waits for anything, so what they say
    /// arrives here and is read at the top of the frame.
    action_updates: Receiver<ActionReport>,
    /// The way back to the thread that runs the action.
    action_updates_tx: Sender<ActionReport>,
    /// The sounds the softphone makes on its own: the ringtone and the
    /// ringback.
    ///
    /// The player opens the speaker on a thread of its own, so neither
    /// the interface nor the SIP stack waits for it (§6).
    sound: qsoftphone_media::SoundPlayer,
    /// The call that is ringing, when one is.
    ///
    /// The sound belongs to a call: the ringtone stops when that call
    /// is answered, and the ringback when it is. Another call ending
    /// must not silence it.
    ringing: Option<String>,
    /// The redirect of a call that is still ringing.
    redirect: RedirectState,
    /// Whether the user has picked the call the panel is showing.
    ///
    /// The panel follows the call that is answered — unless the user
    /// has picked another one that is up. That pick is theirs, and it
    /// holds until the call they picked ends.
    active_pinned: bool,
    /// The native file dialog.
    ///
    /// It is the operating system's own "pick a file" window, and it
    /// is open on a thread of its own: a window that stays open until
    /// the user has answered must not stand on the interface thread
    /// (§3). What it says arrives on a channel and is drained at the
    /// top of the frame.
    picker: Picker,
    /// The handle that asks the window to be drawn again.
    ///
    /// Everything that arrives from outside egui (§3) wakes it: the
    /// registration, the calls, the media, the history, the result of a
    /// script. So the window is drawn when there is something to draw,
    /// and not ten times a second when there is not.
    wake: Wake,
    /// Whether the wake has been pointed at the window yet.
    ///
    /// The callback needs egui's own context, and the context only
    /// exists once the window is up — so it is installed on the first
    /// frame.
    wake_armed: bool,
}

/// The state of the redirect popup.
///
/// §5.7's modal has a third button: the call can be sent somewhere
/// else before it is answered.
#[derive(Debug, Clone, Default)]
struct RedirectState {
    /// Whether the redirect is being asked for.
    open: bool,
    /// Where the call is going.
    target: String,
}

/// What a call event asks the sound to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SoundAction {
    /// A call is coming in: ring.
    Ringtone,
    /// The phone we called is ringing: ring back.
    Ringback,
    /// The call is over: stop.
    Stop,
}

/// What the background media work has to say.
enum MediaUpdate {
    /// The sound card's devices.
    Devices(Vec<DeviceInfo>),
    /// The cameras of this machine.
    Cameras(Vec<qsoftphone_media::CameraDevice>),
    /// The test sound has finished — or could not be played.
    SoundTest(Result<(), String>),
    /// The echo test has finished — or could not be run.
    EchoTest(Result<qsoftphone_media::EchoReport, String>),
}

/// What the test sound is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SoundTest {
    /// Nothing has been asked for.
    Idle,
    /// The tone is playing.
    Playing,
    /// The tone has been played.
    Done,
    /// The tone could not be played.
    Failed(String),
}

/// What the echo test is doing.
///
/// The echo test is the microphone, played back through the speaker:
/// speak, and hear yourself. It is the only test of the sound card
/// that a user can do alone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EchoTest {
    /// Nothing has been asked for.
    Idle,
    /// The microphone is being played back.
    Running,
    /// The test has finished, with what it heard.
    Done {
        /// What it heard, in words.
        text: String,
        /// The speaker it played through.
        ///
        /// A headphone jack is the commonest reason a test is silent,
        /// and the name is what says so.
        speaker: String,
    },
    /// The test could not be run.
    Failed(String),
}

/// Which page the middle panel shows.
///
/// The dialer is what the window opens on: a softphone is for calling.
/// The history is a page away, and so are the settings — the codecs,
/// the sound card and the test sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// The dialer and the calls.
    Call,
    /// The call history.
    History,
    /// The text messages.
    Messages,
    /// The account settings.
    Account,
    /// The sound and the codecs.
    Settings,
}

/// What the user asked the "Add another account" form to do.
///
/// The form is a collapsible block at the bottom of the account page,
/// and the page is taller than a short window — so the **+ Add** button
/// in the left panel has to be able to open it, or the button is a
/// button that makes the user hunt for the thing it opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum AddAccountForm {
    /// Leave the form as it is.
    #[default]
    Leave,
    /// Open the form.
    Open,
    /// Close it again.
    Close,
}

/// What the UI shows about one call.
#[derive(Debug, Clone, Default)]
struct CallView {
    /// The account the call belongs to.
    account_id: String,
    /// The SIP Call-ID.
    call_id: String,
    /// Which way the call was going.
    direction: Option<Direction>,
    /// The peer: the caller for an incoming call, the callee for an
    /// outgoing one — the user-part, the way the list shows it.
    peer: String,
    /// The peer's full URI, as the stack saw it.
    ///
    /// The history row keeps the URI and derives the number from it
    /// (§5.3), so the URI has to survive the call.
    peer_uri: String,
    /// The resolved display name of the peer.
    caller_id: String,
    /// The number the remote party actually dialled.
    dialed_number: String,
    /// Where the call was sent, when it was forwarded.
    ///
    /// The number the call went to — the one the user pressed **Forward**
    /// on, or the one the account's rule sends it to. Empty = the call
    /// was not forwarded.
    forwarded_to: String,
    /// `initiating`, `ringing`, `connected`, `ended`.
    state: String,
    /// The last DTMF digit that arrived.
    digit: String,
    /// Whether the call is over.
    ended: bool,
    /// Whether the call is already in the history.
    ///
    /// A call is recorded **once**: the row is the call's, and a call
    /// that is forwarded ends twice — the `302` ends it here, and the
    /// dialog may end later as well. The second end must not write a
    /// second row.
    recorded: bool,
    /// When the call started, epoch milliseconds.
    started_at: i64,
    /// When it ended, epoch milliseconds.
    ended_at: i64,
    /// Whether the call was answered.
    answered: bool,
    /// Whether this call is on hold, as far as the app knows.
    ///
    /// It is set when the app asks for the hold and when the peer takes
    /// it (`CallOnHold`), and it comes off when the peer puts it back
    /// (`CallResumed`) or when the user asks for the resume.
    ///
    /// The app keeps it so it does not ask the peer twice for the same
    /// hold — and so the row knows the call is waiting without having
    /// to read the state again.
    hold_requested: bool,
    /// The final SIP status code.
    sip_code: i32,
    /// The final SIP reason phrase.
    hangup_cause: String,
    /// The transfer banner: what the transfer is doing (§5.6).
    transfer_status: String,
    /// How far the transfer has got (§5.6).
    transfer_progress: Option<TransferProgress>,
}

/// What the user is doing with a transfer (§5.6).
///
/// The blind transfer is one action: name a target, and the REFER goes
/// out. The attended one is three: place a consultation, wait for it
/// to be answered, and then send the REFER that points at it. The
/// third is the **feature code**: the PBX does the transfer and the
/// app only types, the way a hardware phone's transfer key works.
#[derive(Debug, Clone)]
struct TransferState {
    /// The call being transferred.
    source_call_id: String,
    /// The consultation call, once it has been placed.
    consultation_call_id: Option<String>,
    /// What the user typed as the target.
    target: String,
    /// Whether the popup is open.
    open: bool,
    /// Whether the popup is asking for the PBX's feature code.
    feature_code: bool,
    /// The PBX's feature code.
    ///
    /// Asterisk's `*2` is the blind transfer code and `*3` the
    /// attended one; both are dialplan extensions, so which one is
    /// right depends on the server.
    prefix: String,
    /// Whether the source call is on hold because of the consultation.
    ///
    /// The hold is **ours** — we put the leg on hold so the user
    /// would not hear the old peer while the consultation was up — so
    /// we are the ones who take it off again when the consultation is
    /// over or the transfer failed.
    source_held: bool,
    /// Whether the REFER has gone out.
    ///
    /// After it has, the transfer is the **server's** business: it was
    /// told to take the consultation over, and it reports how that went
    /// over the NOTIFY (RFC 3515 §3.4). The consultation dying is then
    /// the expected outcome rather than the transfer being called off —
    /// and the hold stays on until the server says how it went, because
    /// taking it off now would put the user's voice back on the old
    /// peer's line while the server is bridging.
    refer_sent: bool,
}

impl Default for TransferState {
    fn default() -> Self {
        Self {
            source_call_id: String::new(),
            consultation_call_id: None,
            target: String::new(),
            open: false,
            feature_code: false,
            prefix: "*2".to_string(),
            source_held: false,
            refer_sent: false,
        }
    }
}

/// How far the consultation of an attended transfer has got (§5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsultationState {
    /// The consultation is being dialled.
    ///
    /// The target has not rung yet, so the server has not named the
    /// call and cannot be told to take it over.
    Dialling,
    /// The target is ringing.
    ///
    /// The transfer can be completed here: the server holds it and
    /// bridges when the target answers.
    Ringing,
    /// The target answered: the transfer can be completed.
    Answered,
    /// The consultation is over — it failed, or it was hung up.
    Ended,
}

/// What the transfer popup says about the consultation.
///
/// The C++'s wording (`src/ui/Dialer.qml`).
fn consultation_caption(state: ConsultationState) -> &'static str {
    match state {
        ConsultationState::Answered => {
            "Consultation answered — speak to the target, then complete the transfer."
        }
        ConsultationState::Ringing => "Ringing the target…",
        ConsultationState::Dialling => "Dialing…",
        ConsultationState::Ended => "Consultation ended.",
    }
}

/// What the history page asked for when a button was pressed.
#[derive(Debug, Clone)]
enum HistoryAction {
    /// Expand or collapse a row.
    Toggle(i64),
    /// Redial a call.
    ///
    /// The record is boxed: it is a wide struct, and an enum that
    /// carries it whole makes every action as wide as the widest
    /// variant.
    Redial(Box<CallRecord>),
}

/// The account form.
///
/// The same shape backs the "add account" fields and the editor for
/// the selected account, so a field that exists in one exists in the
/// other.
#[derive(Debug, Clone, Default)]
struct Draft {
    label: String,
    registrar: String,
    user: String,
    password: String,
    transport: String,
    domain: String,
    outbound_proxy: String,
    caller_id_header: String,
    dialed_number_header: String,
    /// The WAV file this account rings with. Empty = the app's own.
    ringtone_file: String,
    /// The extra headers this account puts on its calls.
    ///
    /// A name and a value, in the order the user put them in. A row
    /// with no name is not a header and is dropped when the account is
    /// saved.
    custom_headers: Vec<(String, String)>,
    /// The extensions whose Busy Lamp Field this account watches.
    ///
    /// A pair: the extension to watch, and the number to dial for it.
    blf_extensions: Vec<BlfEntry>,
    /// The prefix that picks up a call that is ringing on one of them.
    ///
    /// Empty = the pickup is off.
    blf_pickup_prefix: String,
    /// The number this account's calls are forwarded to.
    ///
    /// Empty = the calls are not forwarded.
    forward_to: String,
    /// How long a call rings before it is forwarded, in seconds.
    ///
    /// "0" = at once: the call is forwarded the moment it arrives.
    forward_delay_sec: String,
    /// The status the account shows: the id of a status.
    ///
    /// The statuses themselves are the user's and live in the settings
    /// file, so this is a word and not a list of them.
    status: String,
}

impl Draft {
    /// A new account from the form.
    ///
    /// The id and the timestamps are left empty — the store fills them
    /// in.
    fn to_account(&self) -> Account {
        let mut account = Account::new(
            self.label.trim(),
            self.registrar.trim(),
            self.user.trim(),
            self.password.clone(),
            self.transport.trim(),
        );
        account.domain = self.domain.trim().to_string();
        account.outbound_proxy = self.outbound_proxy.trim().to_string();
        account.caller_id_header = self.caller_id_header.trim().to_string();
        account.dialed_number_header = self.dialed_number_header.trim().to_string();
        account.ringtone_file = self.ringtone_file.trim().to_string();
        account.custom_headers = Self::clean_headers(&self.custom_headers);
        account.blf_extensions = Self::clean_entries(&self.blf_extensions);
        account.blf_pickup_prefix = self.blf_pickup_prefix.trim().to_string();
        account.forward_to = self.forward_to.trim().to_string();
        account.forward_delay_sec = self.forward_delay_sec.trim().parse().unwrap_or(0);
        account.status = self.status.trim().to_string();
        account
    }

    /// The form filled in from an account.
    fn from_account(account: &Account) -> Self {
        Self {
            label: account.label.clone(),
            registrar: account.registrar.clone(),
            user: account.user.clone(),
            password: account.password.clone(),
            transport: account.transport.clone(),
            domain: account.domain.clone(),
            outbound_proxy: account.outbound_proxy.clone(),
            caller_id_header: account.caller_id_header.clone(),
            dialed_number_header: account.dialed_number_header.clone(),
            ringtone_file: account.ringtone_file.clone(),
            custom_headers: account.custom_headers.clone(),
            blf_extensions: account.blf_extensions.clone(),
            blf_pickup_prefix: account.blf_pickup_prefix.clone(),
            forward_to: account.forward_to.clone(),
            forward_delay_sec: account.forward_delay_sec.to_string(),
            status: account.status.clone(),
        }
    }

    /// The watched extensions that are worth keeping.
    ///
    /// A row with no extension is not a watch — the user typed a dial
    /// number and left the extension blank, or cleared it — so it is
    /// dropped when the account is saved. A row with an extension and
    /// no dial number is the ordinary case: the lamp is dialled as the
    /// extension itself.
    fn clean_entries(entries: &[BlfEntry]) -> Vec<BlfEntry> {
        entries
            .iter()
            .map(|entry| BlfEntry {
                watch: entry.watch.trim().to_string(),
                dial: entry.dial.trim().to_string(),
            })
            .filter(|entry| !entry.watch.is_empty())
            .collect()
    }

    /// The headers that are worth keeping.
    ///
    /// A row with no name is not a header — the user typed a value and
    /// left the name blank, or cleared the name — so it is dropped when
    /// the account is saved. A row with a name and no value **is** one:
    /// `X-Ticket:` with nothing after it is a header with an empty
    /// value, and a PBX can want that.
    ///
    /// The name is checked for legality here as well as on the way out,
    /// so the user is told while the account is still open rather than
    /// when the next call goes out.
    fn clean_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
            .filter(|(name, _)| !name.is_empty())
            .collect()
    }
}

impl QSoftphoneApp {
    pub fn new(
        paths: AppPaths,
        db: Db,
        config: AppConfig,
        runtime: tokio::runtime::Handle,
        sessions: SessionRegistry,
        bus: CallBus,
        call_events: tokio::sync::mpsc::UnboundedReceiver<qsoftphone_sip::CallUpdate>,
    ) -> Self {
        let accounts = AccountStore::new(&db).list().unwrap_or_default();
        // Prefer the account the settings file points at; fall back
        // to the first one.
        let selected = config
            .active_account_id
            .as_ref()
            .and_then(|id| accounts.iter().position(|a| &a.id == id))
            .or_else(|| (!accounts.is_empty()).then_some(0));
        // The history reads and writes the same database, on the
        // runtime (§6).
        let db = Arc::new(db);
        // One wake for the whole app: the call bus carries it, and
        // everything that produces an event — the SIP stack, the
        // history, the scripts, the file dialog — uses it to ask the
        // window to be drawn again.
        let wake = bus.wake();
        let history = HistoryService::new(runtime.clone(), db.clone(), wake.clone());
        let mut calls =
            CallManager::new(runtime.clone(), sessions.clone(), bus.clone(), call_events);
        // The media settings are shared with the registrar: the codec
        // the user picks has to reach the offer that is built.
        calls.set_media_config(media_config_of(&config));
        // And so are the video settings: the picture is a second
        // stream beside the audio, and the codecs the user picks have
        // to reach the offer that is built.
        calls.set_video_config(video_config_of(&config));
        // And so are the auto-answer settings: the call layer holds a
        // copy of them, and the copy has to be the one the user has
        // chosen.
        calls.set_auto_answer(config.auto_answer.clone());
        let blf = qsoftphone_sip::BlfManager::new(sessions.clone(), runtime.clone());
        // The text messages: a bus of their own, so the published
        // `CallEvent` contract — a port of the C++'s — stays a contract
        // of **calls**. The registrar hands the bus to the incoming
        // loop, and the interface drains the other end of it.
        let (messages, message_events) = qsoftphone_sip::MessageBus::new();
        let message_manager = qsoftphone_sip::MessageManager::new(
            runtime.clone(),
            sessions.clone(),
            messages.clone(),
            message_events,
        );
        let message_service = MessageService::new(runtime.clone(), db.clone(), wake.clone());
        let (media_updates_tx, media_updates) = std::sync::mpsc::channel();
        let (action_updates_tx, action_updates) = std::sync::mpsc::channel();
        let mut app = Self {
            paths,
            db,
            config,
            runtime: runtime.clone(),
            registrations: RegistrationManager::new(
                runtime.clone(),
                sessions.clone(),
                bus.clone(),
                messages,
            ),
            calls,
            blf,
            sessions: sessions.clone(),
            tray: None,
            hidden: false,
            call_bar: CallBar::new(wake.clone()),
            call_bar_acted: None,
            quitting: false,
            history,
            history_rows: Vec::new(),
            history_query: String::new(),
            history_direction: None,
            history_expanded: None,
            message_manager,
            message_service,
            message_conversations: Vec::new(),
            message_lines: Vec::new(),
            message_unread: 0,
            message_peer: None,
            message_text: String::new(),
            message_to: String::new(),
            message_waiting: HashMap::new(),
            call_views: HashMap::new(),
            call_order: Vec::new(),
            active_call_id: None,
            transfer: TransferState::default(),
            view: View::Call,
            dial_number: String::new(),
            states: HashMap::new(),
            accounts,
            selected,
            new_account: Draft {
                transport: "udp".to_string(),
                ..Default::default()
            },
            add_account_form: AddAccountForm::default(),
            add_form_scroll: 0,
            edit_accounts: HashMap::new(),
            open_groups: HashSet::new(),
            status: "Ready.".to_string(),
            theme_applied: false,
            first_frame_drawn: false,
            devices: Vec::new(),
            devices_loaded: false,
            cameras: Vec::new(),
            cameras_loaded: false,
            video_texture: None,
            remote_session: qsoftphone_media::is_remote_session(),
            sound_test: SoundTest::Idle,
            echo_test: EchoTest::Idle,
            echo_started: None,
            echo_level: 0.0,
            echo_peak: 0.0,
            echo_levels: None,
            media_updates,
            media_updates_tx,
            action_updates,
            action_updates_tx,
            sound: qsoftphone_media::SoundPlayer::new(),
            ringing: None,
            redirect: RedirectState::default(),
            active_pinned: false,
            picker: Picker::new(wake.clone()),
            wake,
            wake_armed: false,
        };
        app.load_selected();
        // The history is read on the runtime; the rows arrive on the
        // channel and are drained at the top of the frame (§3).
        app.history.query("", None);
        // The hooks that used to be on the account are on the status
        // now, and the ones that are already there are moved.
        app.migrate_legacy_hooks();
        // A status that is waiting to become active starts by itself:
        // the capture of an agent who is already ready starts with the
        // app.
        app.arm_startup_scripts();
        app
    }

    /// Give the app its tray icon.
    ///
    /// The tray is made by whatever starts the app, and not by the app
    /// itself: the tray needs the wake, which the bus carries, and the
    /// tests do not want an icon in the notification area.
    ///
    /// `None` means there is no tray — and then the close button ends
    /// the app, because an app that hides itself and cannot be found
    /// again is worse than one that quits.
    pub fn set_tray(&mut self, tray: Option<Tray>) {
        self.tray = tray;
    }

    /// Move the hooks that used to be on the account onto the status.
    ///
    /// An account saved by an older build has a hook of its own, in a
    /// column of its own, and a status with no hook of its own: the
    /// hook moves to the status, and it moves for **every** account —
    /// which is what the hook was always about. "Online dials 101" was
    /// one line on one account; it is one line on the status now.
    ///
    /// A status that has a hook of its own keeps it: the user wrote
    /// that one last, and it is the one they meant. The old hook is
    /// then dropped — the hook is on the status now, and it is not on
    /// the account.
    fn migrate_legacy_hooks(&mut self) {
        // The hooks of the accounts of an older build, read straight
        // out of the column they were kept in.
        let legacy = match AccountStore::new(&self.db).legacy_hooks() {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "could not read the old hooks");
                return;
            }
        };
        if legacy.is_empty() {
            return;
        }

        let mut moved: Vec<String> = Vec::new();
        for (account_id, json) in legacy {
            let Some(action) = StatusAction::from_legacy_json(&json) else {
                continue;
            };
            // The status the account was in.
            let Some(status_id) = self
                .accounts
                .iter()
                .find(|account| account.id == account_id)
                .map(|account| account.status.clone())
            else {
                continue;
            };
            let Some(status) = self
                .config
                .statuses
                .iter_mut()
                .find(|status| status.id == status_id)
            else {
                continue;
            };
            if status.action.is_some() {
                continue;
            }
            // The old hook was the **action** of the status — the
            // dial that tells the PBX that the agent is ready — and
            // it still is.
            status.action = StatusHook::of(&action);
            moved.push(account_id);
        }
        if moved.is_empty() {
            return;
        }

        // The statuses are written, and the accounts are let go of the
        // hook they used to carry.
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not write the moved hooks");
        }
        for account_id in moved {
            let _ = AccountStore::new(&self.db).clear_legacy_hook(&account_id);
        }
        tracing::info!("the per-account hooks were moved onto the statuses");
    }

    /// Drain the registration state changes that arrived since the
    /// last frame (§3: events come on a channel and are drained here).
    fn drain_registrations(&mut self) {
        for event in self.registrations.drain() {
            let state = event.state.clone();
            self.status = format!("{} — {}", event.user, state.summary());
            self.states.insert(event.account_id.clone(), state.clone());

            // The Busy Lamp Field. An account that is registered can
            // watch its extensions — a subscription needs a session to
            // go out on, and there is no session until the account is
            // registered.
            if state.is_registered() {
                self.sync_blf(&event.account_id);
            } else if !matches!(state, RegistrationState::Registering) {
                // The account is gone: the lamps go with it.
                self.unwatch_blf(&event.account_id);
            }
        }
    }

    /// Watch the extensions the account says to watch, and stop
    /// watching the ones it no longer does.
    ///
    /// The two lists are compared rather than the whole set replaced:
    /// a subscription that is still there must not be torn down and
    /// built again every time the account is saved, or the lamp would
    /// go dark for a moment every time.
    fn sync_blf(&mut self, account_id: &str) {
        let Some(account) = self.accounts.iter().find(|a| a.id == account_id).cloned() else {
            return;
        };
        let wanted: Vec<BlfEntry> = account.blf_extensions.clone();
        let current: Vec<String> = self
            .blf
            .lamps(account_id)
            .into_iter()
            .map(|lamp| lamp.extension)
            .collect();

        for extension in current.iter() {
            if !wanted.iter().any(|entry| entry.watch.trim() == *extension) {
                self.blf.unwatch(account_id, extension);
            }
        }
        for entry in wanted.iter() {
            let watch = entry.watch.trim();
            if watch.is_empty() || current.iter().any(|seen| seen == watch) {
                continue;
            }
            if let Err(e) = self.blf.watch(account_id, entry) {
                self.status = format!("Could not watch extension {watch}: {e}");
            }
        }
    }

    /// Stop watching every extension of an account.
    fn unwatch_blf(&mut self, account_id: &str) {
        for lamp in self.blf.lamps(account_id) {
            self.blf.unwatch(account_id, &lamp.extension);
        }
    }

    /// What a press on a lamp does.
    ///
    /// The lamp is a button, and what the button does depends on what
    /// the lamp says:
    ///
    /// * a lamp that says **ringing** is a call to take over — the
    ///   **pickup number** is dialled (the prefix the account has, and
    ///   the extension), and the PBX hands the call over. This is the
    ///   Yealink's way, and the way a person takes over a call that is
    ///   ringing at somebody else's desk;
    /// * any other lamp is the extension itself: the number the
    ///   account has for it is dialled, the way it always was.
    ///
    /// **The pickup is never made on its own.** The app does not dial a
    /// call the user did not ask for: a softphone that answers other
    /// people's calls on its own is a softphone nobody leaves running.
    ///
    /// Two of the app's own calls say **no** to the pickup, and the
    /// press falls back to the plain call:
    ///
    /// * the extension is the account's **own number** — the app *is*
    ///   that extension, and the lamp is talking about the app's own
    ///   calls. An account that watches itself is what an account does
    ///   by accident;
    /// * the app already has a call up **to that extension** — the lamp
    ///   is busy because of the app's own call, and picking it up would
    ///   be picking up the call the app is already in.
    fn pick_up_or_call(&mut self, account: &Account, watch: &str, dial: &str, state: BlfState) {
        if state == BlfState::Ringing && self.may_pick_up(account, watch) {
            if let Some(number) = account.pickup_target(watch) {
                tracing::info!(
                    extension = %watch,
                    number = %number,
                    "a ringing lamp was pressed: the call is picked up"
                );
                let _ = self.place_call_on(account, &number);
                return;
            }
        }
        let _ = self.place_call_on(account, dial);
    }

    /// Whether the app may pick a call up on this extension.
    ///
    /// Two things say **no**, and both are the app's own calls:
    ///
    /// * the extension is the account's **own number** — the app *is*
    ///   that extension, and the lamp is talking about the app's own
    ///   calls. An account that watches itself is what an account does
    ///   by accident, and the pickup that follows is the app picking
    ///   up its own call;
    /// * the app already has a call up **to that extension** — the
    ///   lamp is busy because of the app's own call, and picking it up
    ///   would be picking up the call the app is already in.
    fn may_pick_up(&self, account: &Account, extension: &str) -> bool {
        if extension == account.user.trim() {
            return false;
        }
        !self.has_a_call_to(account, extension)
    }

    /// Bring the window back from the tray.
    ///
    /// The window comes back **in front**: a call that is waiting is
    /// worth the user's attention, and a window that appears behind
    /// the other windows is a window nobody sees.
    fn show_the_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        tracing::info!("the window is coming back");
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if let Some(tray) = self.tray.as_mut() {
            tray.set_window_visible(true);
        }
    }

    /// Put the window away.
    ///
    /// The app does not stop: it stays registered, the lamps keep their
    /// state, and the calls still come in — and a call that comes in
    /// brings the window back.
    fn hide_the_window(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        tracing::info!("the window is going to the tray");
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        if let Some(tray) = self.tray.as_mut() {
            tray.set_window_visible(false);
        }
    }

    /// What the tray asked for.
    ///
    /// The tray's events arrive on their own thread and are read here,
    /// where the window is: the interface thread is the only place
    /// that may touch the window (§3).
    fn drain_tray(&mut self, ctx: &egui::Context) {
        let Some(tray) = self.tray.as_ref() else {
            return;
        };
        let actions = tray.poll();
        for action in actions {
            tracing::info!(?action, "the tray asked for something");
            match action {
                TrayAction::Show => self.show_the_window(ctx),
                TrayAction::Hide => self.hide_the_window(ctx),
                TrayAction::Quit => {
                    // The app is on its way out: the window may close
                    // for real this time.
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    /// The close button does not end the app: it puts it in the tray.
    ///
    /// An app that hides itself has to say where it went, and the tray
    /// icon does: the menu has **Quit**, and a click on the icon brings
    /// the window back. Without a tray icon there is nowhere to hide
    /// to, so the close ends the app as it always did.
    fn handle_the_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|input| input.viewport().close_requested()) {
            self.on_close_requested(ctx);
        }
    }

    /// The close button was pressed.
    ///
    /// `true` when the app hid instead of ending: the window goes to
    /// the tray and the app keeps working.
    fn on_close_requested(&mut self, ctx: &egui::Context) -> bool {
        if self.quitting || self.tray.is_none() {
            return false;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.hide_the_window(ctx);
        true
    }

    /// What the tray icon says: grey when the app is not registered,
    /// green when it is, amber when a call is waiting.
    fn paint_the_tray(&mut self) {
        // The state is worked out first: the app cannot be borrowed
        // while it is being asked about the tray.
        let calling = self
            .calls()
            .iter()
            .any(|call| !call.ended && (call.state == "ringing" || call.state == "incoming"));
        let registered = self
            .accounts
            .iter()
            .any(|account| self.registration_state(&account.id).is_registered());
        let state = if calling {
            TrayState::Calling
        } else if registered {
            TrayState::Ready
        } else {
            TrayState::Idle
        };
        // And who is calling: the icon says that a call is waiting, and
        // the tooltip says who. The user finds out without opening
        // anything.
        //
        // It is worked out before the tray is borrowed: the app cannot
        // be borrowed while it is being asked about the tray.
        let detail = self.call_bar_view().map(|view| view.headline());
        if let Some(tray) = self.tray.as_mut() {
            tray.set_state(state);
            tray.set_detail(detail);
        }
    }

    /// Whether the app's window is out of the way.
    ///
    /// Two things put it out of the way: the close button, which puts it
    /// in the tray, and the minimise button, which puts it on the
    /// taskbar where nobody looks. A call that comes in while the window
    /// is out of the way is said in the **call bar** — a small window of
    /// its own — and not by taking the screen.
    fn window_is_away(&self, ctx: &egui::Context) -> bool {
        self.hidden
            || ctx
                .input(|input| input.viewport().minimized)
                .unwrap_or(false)
    }

    /// What the bar — and the tray's tooltip — says about the call
    /// that is coming in.
    ///
    /// `None` when there is no call coming in.
    fn call_bar_view(&self) -> Option<CallBarView> {
        let call = self.incoming_call()?;
        Some(CallBarView {
            call_id: call.call_id.clone(),
            account: self.account_name_of(&call.account_id),
            number: call.peer.clone(),
            caller: call.caller_id.clone(),
        })
    }

    /// What the user did in the call bar.
    ///
    /// The bar is a window of its own, and what the user did in it
    /// arrives here — on the app's window's thread, which is the only
    /// place that may touch the calls (§3).
    fn drain_the_call_bar(&mut self, ctx: &egui::Context) {
        for action in self.call_bar.take_actions() {
            tracing::info!(?action, "the call bar was used");
            // The call the user acted on. The bar does not come back
            // for it: the user has said what they want.
            let acted = self.incoming_call().map(|call| call.call_id.clone());
            match action {
                CallBarAction::Answer => {
                    self.answer_call();
                    // The user is going to talk, and the call page is
                    // where the talk happens: the window comes back.
                    self.show_the_window(ctx);
                }
                CallBarAction::Decline => {
                    self.decline_call();
                    // The app stays in the tray, where it was.
                }
                CallBarAction::Ignore => {
                    // The call keeps ringing; the bar goes away.
                }
            }
            if let Some(call_id) = acted {
                self.call_bar_acted = Some(call_id);
            }
            self.call_bar.close();
        }
    }

    /// Whether the call bar is on the screen, and what it says.
    ///
    /// The bar is for the app whose window is **out of the way**: in the
    /// tray, or minimised on the taskbar. When the window is on the
    /// screen, the call page says who is calling already, and two
    /// windows saying the same thing is one window too many.
    fn sync_the_call_bar(&mut self, ctx: &egui::Context) {
        let ringing = self.incoming_call().map(|call| call.call_id.clone());
        let acted = self.call_bar_acted.clone();
        let view = if self.window_is_away(ctx) {
            self.call_bar_view()
        } else {
            None
        };
        // A call the user has already acted on does not get the bar
        // again.
        let view = view.filter(|view| acted.as_deref() != Some(view.call_id.as_str()));
        match view {
            Some(view) => {
                if !self.call_bar.is_open() {
                    tracing::info!(caller = %view.headline(), "the call bar is on the screen");
                }
                self.call_bar.open(view);
            }
            None => {
                self.call_bar.close();
                // The call is over: the next one may be said again.
                if ringing.is_none() {
                    self.call_bar_acted = None;
                }
            }
        }
        self.call_bar.sync_visibility(ctx);
    }

    /// Whether the app has a call up to this extension.
    ///
    /// The number that was dialled is the extension itself — that is
    /// what the lamp button dials — or the pickup number, which is the
    /// prefix and the extension. Both are the app's own call, and both
    /// are what the lamp is talking about.
    fn has_a_call_to(&self, account: &Account, extension: &str) -> bool {
        let pickup = account.pickup_target(extension);
        self.calls().iter().any(|call| {
            if call.ended {
                return false;
            }
            [call.dialed_number.as_str(), call.peer.as_str()]
                .iter()
                .any(|target| {
                    !target.is_empty()
                        && (*target == extension || Some(*target) == pickup.as_deref())
                })
        })
    }

    /// Drain the call events that arrived since the last frame.
    fn drain_calls(&mut self) {
        for update in self.calls.drain() {
            let event = update.event;
            if event.call_id.is_empty() {
                continue;
            }
            let call_id = event.call_id.clone();
            // Which account the call is on. The event's own account id
            // is a number from the core model; this is the app's
            // account id, and it is the one the ringtone is looked up
            // with.
            let account_id = update.account_id.clone();

            let is_new = !self.call_views.contains_key(&call_id);

            // The account's forwarding rule.
            //
            // An account can say that everything that comes in goes
            // somewhere else. A rule that forwards **at once** is the
            // case the app has to know about: the call is on its way
            // to the target before the user hears it, and a ringtone
            // for a call that is gone is a lie.
            //
            // The rule is read **before** the call's row is borrowed:
            // reading it borrows the app, and the row is a borrow of
            // the app's own map.
            let rule = self.forward_rule_of(&account_id);
            let forwarded_at_once = rule
                .as_ref()
                .is_some_and(|rule| rule.is_on() && rule.delay.is_zero());

            let view = self
                .call_views
                .entry(call_id.clone())
                .or_insert_with(|| CallView {
                    call_id: call_id.clone(),
                    started_at: now_ms(),
                    ..Default::default()
                });
            if is_new {
                self.call_order.push(call_id.clone());
            }

            // What the sound does is decided before the call's row is
            // borrowed: the player belongs to the app, not to the row.
            let sound = match event.event_type {
                CallEventType::IncomingCall if !forwarded_at_once => Some(SoundAction::Ringtone),
                CallEventType::OutgoingCallRinging if !event.has_early_media => {
                    Some(SoundAction::Ringback)
                }
                CallEventType::CallAnswered | CallEventType::CallEnded => Some(SoundAction::Stop),
                _ => None,
            };

            // Whether the transfer failed — the hold comes off then.
            let mut failed = false;

            view.account_id = account_id.clone();
            if let Some(direction) = event.call_direction {
                view.direction = Some(direction);
            }
            if !event.caller_id.is_empty() {
                view.caller_id = event.caller_id.clone();
            }
            if !event.dialed_number.is_empty() {
                view.dialed_number = event.dialed_number.clone();
            }
            if !event.call_state.is_empty() {
                view.state = event.call_state.clone();
            }
            if !event.digit.is_empty() {
                view.digit = event.digit.clone();
            }
            if event.sip_code != 0 {
                view.sip_code = event.sip_code;
            }
            if !event.hangup_cause.is_empty() {
                view.hangup_cause = event.hangup_cause.clone();
            }
            match event.event_type {
                CallEventType::IncomingCall => {
                    // The event carries the peer's URI; the list shows
                    // the user-part of it.
                    view.peer_uri = event.caller.clone();
                    view.peer = sip_uri_user_part(&event.caller);
                    // A rule that forwards **at once** keeps the call
                    // off the screen: it is already on its way to the
                    // target, and a modal for a call that is gone is a
                    // modal the user cannot dismiss.
                    //
                    // The call is still a call, and it is still in the
                    // history — the row says **Forwarded** and names the
                    // number it went to.
                    if forwarded_at_once {
                        if let Some(rule) = rule.as_ref() {
                            view.state = "forwarded".to_string();
                            view.forwarded_to = rule.number().to_string();
                        }
                    }
                    // A call is coming in: show the call page, not the
                    // account settings.
                    self.view = View::Call;
                    // And if the app is in the tray, the **call bar**
                    // says who is calling: a window of its own, in the
                    // corner of the screen, with **Answer** and
                    // **Decline** on it.
                    //
                    // The app's own window does not come back for it:
                    // the user asked for the call to be said in one
                    // place, and a window that takes over the screen
                    // is the thing the bar was made to avoid. The
                    // window comes back when the call is **answered** —
                    // that is where the talk happens.
                    //
                    // The bar is opened in `sync_the_call_bar`, after
                    // this row's borrow is over: the app cannot be
                    // borrowed while it is being asked about a call.
                }
                CallEventType::OutgoingCallInitiated => {
                    view.peer_uri = event.callee.clone();
                    view.peer = sip_uri_user_part(&event.callee);
                }
                CallEventType::OutgoingCallRinging => {
                    // The peer's `180 Ringing` carried no SDP, so there
                    // is no early media to hear: the softphone makes
                    // its own ringback, the way the C++'s
                    // `RingbackPlayer` does.
                }
                CallEventType::CallAnswered => {
                    view.answered = true;
                    // The call the user has just answered is the one
                    // they are talking to, so the panel follows it —
                    // unless the user has picked another call that is
                    // up, which is their choice and not ours to
                    // overrule.
                    //
                    // Otherwise the keypad would send its tones to
                    // some other call.
                    if !self.active_pinned {
                        self.active_call_id = Some(call_id.clone());
                    }
                }
                CallEventType::CallOnHold => {
                    // The peer has taken the hold: the call is waiting,
                    // and the app knows it.
                    view.hold_requested = true;
                }
                CallEventType::CallResumed => {
                    // The peer has put it back: the line is talking
                    // again.
                    view.hold_requested = false;
                }
                CallEventType::TransferProgress => {
                    // §5.6: the banner says what the transfer is doing.
                    view.transfer_progress = event.transfer_progress;
                    view.transfer_status = transfer_status_text(
                        event.transfer_progress,
                        event.transfer_code,
                        &event.transfer_reason,
                    );
                    // A transfer that failed leaves the original call
                    // up (§5.6) — and the leg was put on hold for the
                    // consultation, so it comes off hold now.
                    failed = event.transfer_progress == Some(TransferProgress::Failed);
                }
                CallEventType::CallEnded => {
                    view.ended = true;
                    view.ended_at = now_ms();
                    // Where the call went.
                    //
                    // A `302 Moved Temporarily` is the rule sending the
                    // call on: the target is the account's, and the row
                    // has to name it. The one-off **Forward** button
                    // has already put its own target here.
                    if view.forwarded_to.is_empty() && view.sip_code == 302 {
                        if let Some(rule) = rule.as_ref() {
                            view.forwarded_to = rule.number().to_string();
                        }
                    }
                    // The call is over: it belongs in the history
                    // (§5.3).
                    //
                    // Once. A forwarded call ends twice — the `302` ends
                    // it here, and the dialog may end later as well — and
                    // the row is the call's, not the end's.
                    if !view.recorded {
                        view.recorded = true;
                        if let Some(record) = Self::history_record(view) {
                            self.history.record(record);
                        }
                    }
                    // The status line says **what the server said**.
                    //
                    // A call that was refused is not a call that ended:
                    // the pickup code that does not exist, the
                    // extension that is busy, the transfer that was
                    // rejected — the user has to know which, or the
                    // app is guessing on their behalf. "Ready." after
                    // a `404 Not Found` is a lie: nothing is ready.
                    //
                    // It goes back to what it says when there is
                    // nothing to say. It used to stay on "Hanging up…"
                    // for ever, because nothing ever said the call was
                    // over — and a status line that lies about the
                    // state of the app is worse than no status line at
                    // all.
                    self.status = Self::ended_status(view);
                }
                _ => {}
            }

            // The call panel follows the newest call that is not over.
            if !view.ended && self.active_call_id.is_none() {
                self.active_call_id = Some(call_id.clone());
            }

            // The call the user has just taken is the one they are
            // talking to: the other line of the same account goes on
            // hold.
            //
            // This is the **event**, not the button: a call is answered
            // when the peer says so — by the user pressing Answer, by
            // the auto-answer, or by the PBX — and whatever answered
            // it, the other line waits.
            //
            // This is after the row's borrow: the rule needs to look at
            // every call of the account, not at this one.
            if event.event_type == CallEventType::CallAnswered {
                self.hold_the_other_call(&account_id, &call_id);
            }

            // The consultation of an attended transfer is over: there
            // is nothing left to transfer to, so the popup must not
            // keep offering a transfer that cannot work — and the
            // original leg comes off hold.
            //
            // The same is true once the REFER has gone out: the
            // consultation is then the server's business, and the
            // popup is already closed — but the app still has to know
            // that the consultation died.
            //
            // This is after the row's borrow: the rule needs to look
            // at the transfer, not at this one.
            if event.event_type == CallEventType::CallEnded
                && self.transfer.consultation_call_id.as_deref() == Some(call_id.as_str())
                && (self.transfer.open || self.transfer.refer_sent)
            {
                self.consultation_ended();
            }

            // A transfer that failed leaves the original call up, and
            // the leg comes off the hold we put on it.
            if failed {
                self.release_the_held_source();
            }

            // The sound belongs to the call, and the player belongs to
            // the app — so it is touched here, after the row's borrow
            // is over.
            match sound {
                Some(SoundAction::Ringtone) => self.start_ringtone(&call_id, &account_id),
                Some(SoundAction::Ringback) => self.start_ringback(&call_id),
                Some(SoundAction::Stop) => self.stop_ringing(&call_id),
                None => {}
            }

            // And the panel follows the calls that are up.
            //
            // This is after the row's borrow: the rule needs to look
            // at every call, not at this one.
            self.refresh_active_call();
        }
    }

    /// Move the panel to a call that is up, if the one it is showing
    /// is not.
    ///
    /// The panel must never stay on a call that has ended: the user
    /// would be looking at a dead call while a live one is up, and
    /// would have to click the call in the list to see it — and the
    /// keypad, which sends its digits to the active call, would be
    /// dialling a number instead of sending tones.
    ///
    /// The user can still pick another call that is up: this only
    /// moves the panel when the one it is showing is over.
    fn refresh_active_call(&mut self) {
        let active_is_up = self.active_call().is_some_and(|active| !active.ended);
        if active_is_up {
            return;
        }
        // The call the user picked is over: the pick is over with it.
        self.active_pinned = false;
        // The newest call that is still up.
        self.active_call_id = self
            .call_order
            .iter()
            .rev()
            .find(|id| self.call_views.get(*id).is_some_and(|call| !call.ended))
            .cloned();
    }

    /// What the status line says when a call is over.
    ///
    /// A call that was **refused** says what the server said: the
    /// status code and the reason the server gave with it. A call that
    /// ended the ordinary way says "Ready." — there is nothing to
    /// report, and a status line that always has something to say is a
    /// status line nobody reads.
    ///
    /// The code is the server's own: `404` is a number that does not
    /// exist, `486` is a peer that is busy, `603` is a call that was
    /// declined. The app does not translate them — the user reads the
    /// same words the server said.
    ///
    /// The reason often carries the code with it — the server's own
    /// words are `404 Not Found` — and saying it twice is noise, so the
    /// reason is used as it is when it already names the code.
    fn ended_status(view: &CallView) -> String {
        let code = view.sip_code;
        if code < 300 {
            return "Ready.".to_string();
        }
        let peer = view.peer.trim();
        let who = if peer.is_empty() {
            "The call".to_string()
        } else if view.direction == Some(Direction::Incoming) {
            // The call came **from** the peer: it was not dialled to
            // them.
            format!("The call from {peer}")
        } else {
            format!("The call to {peer}")
        };
        let cause = view.hangup_cause.trim();
        if cause.is_empty() {
            format!("{who} failed: {code}.")
        } else if cause.starts_with(&code.to_string()) {
            format!("{who} failed: {cause}.")
        } else {
            format!("{who} failed: {code} {cause}.")
        }
    }

    /// The history row for a finished call — §5.3.
    ///
    /// The remote party is the **caller** for an incoming call and the
    /// **callee** for an outgoing one; never our own extension. The
    /// dialled number is kept separately: it is what a redial uses
    /// (§5.1), and for a DID-forwarded call it is not the remote
    /// party.
    fn history_record(view: &CallView) -> Option<CallRecord> {
        let direction = match view.direction? {
            Direction::Incoming => HistoryDirection::Incoming,
            Direction::Outgoing => HistoryDirection::Outgoing,
        };
        let mut record = match direction {
            HistoryDirection::Incoming => CallRecord::from_incoming(
                view.account_id.clone(),
                view.call_id.clone(),
                view.peer_uri.clone(),
                view.dialed_number.clone(),
                view.caller_id.clone(),
                view.started_at,
                view.ended_at,
                view.sip_code,
                view.hangup_cause.clone(),
                view.answered,
            ),
            _ => CallRecord::from_outgoing(
                view.account_id.clone(),
                view.call_id.clone(),
                view.peer_uri.clone(),
                view.caller_id.clone(),
                view.started_at,
                view.ended_at,
                view.sip_code,
                view.hangup_cause.clone(),
                view.answered,
            ),
        };
        // Where the call went, when it was forwarded.
        //
        // The target is the fact the row is missing without it: a call
        // that was sent to 200 and a call that was let ring look the
        // same otherwise, and they are not the same thing.
        record.forwarded_to = view.forwarded_to.clone();
        // An incoming call that was never answered is a missed call.
        //
        // A **forwarded** call is not one: the customer was sent
        // somewhere else on purpose, and a call that was let ring is a
        // different thing.
        let forwarded = !record.forwarded_to.is_empty();
        record.direction = history_direction(
            record.direction,
            record.answered,
            record.sip_code,
            forwarded,
        );
        Some(record)
    }

    /// Drain the history answers that arrived since the last frame.
    fn drain_history(&mut self) {
        for update in self.history.drain() {
            match update {
                HistoryUpdate::Rows(rows) => self.history_rows = rows,
                HistoryUpdate::Failed(error) => {
                    self.status = format!("The history could not be read: {error}");
                }
            }
        }
    }

    /// Drain the messages that arrived since the last frame.
    ///
    /// Two channels arrive here: the SIP layer's — a message that came
    /// in, or one that went out — and SQLite's — the state of the
    /// conversations. A message that came in is **stored** before it is
    /// shown, so it is still there after the app is closed.
    fn drain_messages(&mut self) {
        for update in self.message_manager.drain() {
            match update {
                qsoftphone_sip::MessageUpdate::Delivered {
                    account_id,
                    peer,
                    peer_name,
                    body,
                    direction,
                } => {
                    self.take_a_message(&account_id, &peer, &peer_name, &body, direction);
                }
                qsoftphone_sip::MessageUpdate::Failed { peer, reason, .. } => {
                    self.report_a_failed_message(&peer, &reason);
                }
                qsoftphone_sip::MessageUpdate::Waiting {
                    account_id,
                    waiting,
                    count,
                    urgent,
                } => {
                    self.take_the_waiting_messages(&account_id, waiting, count, urgent);
                }
            }
        }

        for update in self.message_service.drain() {
            match update {
                MessageUpdate::State {
                    conversations,
                    messages,
                    unread,
                } => {
                    self.message_conversations = conversations;
                    self.message_lines = messages;
                    self.message_unread = unread;
                }
                MessageUpdate::Failed(error) => {
                    self.status = format!("The messages could not be read: {error}");
                }
            }
        }
    }

    /// Take a message that came in, or one that went out.
    ///
    /// The message is **stored** before it is shown, so it is still there
    /// after the app is closed — and the composer is emptied only for a
    /// message that went out.
    fn take_a_message(
        &mut self,
        account_id: &str,
        peer: &str,
        peer_name: &str,
        body: &str,
        direction: MessageDirection,
    ) {
        let incoming = direction == MessageDirection::Incoming;
        let message = TextMessage {
            id: 0,
            account_id: account_id.to_string(),
            peer: peer.to_string(),
            peer_name: peer_name.to_string(),
            direction,
            body: body.to_string(),
            sent_at: now_ms(),
            read: !incoming,
        };
        self.message_service.record(message);

        if incoming {
            self.status = format!("A message came in from {peer}.");
        } else {
            // The composer is emptied **now** — the message went out. A
            // text the user typed in the meantime is left alone.
            if self.message_text.trim() == body.trim() {
                self.message_text.clear();
            }
            self.status = format!("The message to {peer} is on its way.");
        }
    }

    /// Say that a message did not go out.
    ///
    /// The **status line** says it, and the text stays in the composer:
    /// a message that did not go out is not a message, and the user has
    /// to be able to send it again.
    fn report_a_failed_message(&mut self, peer: &str, reason: &str) {
        self.status = format!("The message to {peer} did not go out: {reason}");
    }

    /// Take what the server says is waiting.
    ///
    /// The count comes from the `message-summary` subscription, and the
    /// `Messages-Waiting` header says only **that** something is
    /// waiting — so a count of zero from the header does not erase a
    /// count the subscription gave, and a header that says *no* takes
    /// the indicator away.
    fn take_the_waiting_messages(
        &mut self,
        account_id: &str,
        waiting: bool,
        count: i32,
        urgent: i32,
    ) {
        if !waiting {
            // The server says there is nothing waiting: the indicator
            // goes away, whatever the last count was.
            self.message_waiting.remove(account_id);
            return;
        }
        let known = self.message_waiting.get(account_id);
        let count = if count > 0 {
            count
        } else {
            known.map_or(0, |state| state.count)
        };
        let urgent = if urgent > 0 {
            urgent
        } else {
            known.map_or(0, |state| state.urgent)
        };
        self.message_waiting.insert(
            account_id.to_string(),
            WaitingMessages {
                waiting: true,
                count,
                urgent,
                deleted: 0,
                messages: Vec::new(),
            },
        );
    }

    /// Send the text in the composer.
    ///
    /// The message goes out from the selected account. The composer is
    /// **not** emptied here: the message may still fail, and a message
    /// that did not go out is not a message — the text has to stay where
    /// it is, to be sent again. The composer is emptied when the answer
    /// comes back, in [`QSoftphoneApp::drain_messages`].
    fn send_the_message(&mut self) {
        let text = self.message_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let peer = match self.message_peer.clone() {
            Some(peer) => peer,
            None => self.message_to.trim().to_string(),
        };
        if peer.is_empty() {
            self.status = "A message needs a number to go to.".to_string();
            return;
        }
        let Some(account) = self.selected_account() else {
            self.status = "No account is selected.".to_string();
            return;
        };

        match self.message_manager.send(&account.id, &peer, &text) {
            Ok(()) => {
                // The conversation is opened, so the message that goes out
                // shows up in it.
                if self.message_peer.is_none() {
                    self.message_peer = Some(peer.clone());
                    self.message_service.open(&peer);
                }
                self.status = format!("The message to {peer} is on its way.");
            }
            Err(e) => {
                self.status = format!("The message to {peer} did not go out: {e}");
            }
        }
    }

    /// Open a conversation, and mark its messages as read.
    fn open_the_conversation(&mut self, peer: &str) {
        self.message_peer = Some(peer.to_string());
        self.message_service.open(peer);
    }

    /// Redial a call from the history — §5.1.
    ///
    /// The target is the **peer**: the caller for an incoming call, the
    /// number that was dialled for an outgoing one. The call goes out on
    /// the account the call was on, not on whichever account happens to
    /// be selected now.
    fn redial(&mut self, record: &CallRecord) {
        let account = self
            .accounts
            .iter()
            .find(|account| account.id == record.account_id)
            .or_else(|| self.selected_account())
            .cloned();
        let Some(account) = account else {
            self.status = "There is no account to redial on.".to_string();
            return;
        };
        let target = record.redial_target(&account.user).to_string();
        if target.is_empty() {
            self.status = "That call has no number to redial.".to_string();
            return;
        }
        let _ = self.place_call_on(&account, &target);
    }

    /// Place a call to a target.
    fn place_call_to(&mut self, target: &str) {
        let Some(account) = self.selected_account().cloned() else {
            return;
        };
        let _ = self.place_call_on(&account, target);
    }

    /// Place a call to a target, on a given account.
    ///
    /// The Call-ID of the new call is handed back: the attended
    /// transfer has to know which call is the consultation (§5.6).
    fn place_call_on(&mut self, account: &Account, target: &str) -> Option<String> {
        let target = target.trim().to_string();
        if target.is_empty() {
            return None;
        }
        // The echo test is holding the sound card. A call that starts
        // now would open the microphone a second time, and two clients
        // on one endpoint is what makes the audio break up.
        if self.echo_test == EchoTest::Running {
            self.status = "The echo test is running — wait for it to finish.".to_string();
            return None;
        }
        // The dialer shows what is being called, so a redial from the
        // history is visible too.
        self.dial_number = target.clone();
        match self.calls.place_call(&account.id, &target) {
            Ok(call_id) => {
                self.active_call_id = Some(call_id.clone());
                // The app chose this call: the panel follows it, and
                // it is not the user's pick.
                self.active_pinned = false;
                self.view = View::Call;
                self.status = format!("Calling {target}…");
                // The call the user is dialling is the one they are
                // talking to: the other line goes on hold.
                self.hold_the_other_call(&account.id, &call_id);
                Some(call_id)
            }
            Err(e) => {
                self.status = format!("Could not place the call: {e}");
                None
            }
        }
    }

    /// Start a blind transfer (§5.6).
    ///
    /// The REFER goes out to the peer we are talking to, and that peer
    /// puts the new leg up. The original call is released when the new
    /// leg is answered — that happens in the call layer, not here.
    fn transfer_blind(&mut self, call: &CallView) {
        let target = self.transfer.target.trim().to_string();
        if target.is_empty() {
            self.status = "A transfer needs a target.".to_string();
            return;
        }
        match self
            .calls
            .transfer_blind(&call.account_id, &call.call_id, &target)
        {
            Ok(()) => {
                self.transfer.open = false;
                self.status = format!("Transferring to {target}…");
            }
            Err(e) => self.status = format!("The transfer did not start: {e}"),
        }
    }

    /// Transfer by the PBX's feature code — the hardware phone's way.
    ///
    /// There is no REFER and no consultation: the code is typed and
    /// the server takes the transfer over. The C++ has the same third
    /// method (`*2<target>#`), for the same reason — a server that
    /// does not honour a REFER is a server this gets through.
    fn transfer_by_code(&mut self, call: &CallView) {
        let prefix = self.transfer.prefix.trim().to_string();
        let target = self.transfer.target.trim().to_string();
        if target.is_empty() {
            self.status = "A transfer needs a target.".to_string();
            return;
        }
        match self
            .calls
            .transfer_by_feature_code(&call.account_id, &call.call_id, &prefix, &target)
        {
            Ok(()) => {
                self.transfer.open = false;
                self.transfer.feature_code = false;
                self.status = format!("Transferring to {target} by feature code…");
            }
            Err(e) => self.status = format!("The transfer did not start: {e}"),
        }
    }

    /// Place the consultation of an attended transfer (§5.6).
    ///
    /// The consultation is a second call, to the party the call is
    /// being handed over to. It goes on the same account as the
    /// original call: a transfer between two accounts is not a thing
    /// a softphone does.
    ///
    /// The original call goes **on hold** while the consultation is up:
    /// the peer must not hear the conversation with the third party,
    /// and the user must not hear the peer while the consultation is
    /// ringing — that is two sounds at once, and the user hears the
    /// other party and the ring tone together.
    ///
    /// The hold is a real one (a re-INVITE with `a=sendonly`, RFC 3264
    /// §5), as it is in the C++: `CallController::holdCall` before the
    /// consultation is dialled, `unholdCall` when the transfer is
    /// called off.
    fn start_consultation(&mut self, call: &CallView) {
        let target = self.transfer.target.trim().to_string();
        if target.is_empty() {
            self.status = "A transfer needs a target.".to_string();
            return;
        }
        let Some(account) = self
            .accounts
            .iter()
            .find(|account| account.id == call.account_id)
            .cloned()
        else {
            self.status = "There is no account to transfer on.".to_string();
            return;
        };

        // The original leg goes on hold **first**: the user must not
        // hear the other party while the consultation is dialling.
        let held = self.calls.hold(&call.account_id, &call.call_id).is_ok();
        let _ = self
            .calls
            .set_mic_muted(&call.account_id, &call.call_id, true);

        let Some(consultation) = self.place_call_on(&account, &target) else {
            // The consultation could not be placed: give the original
            // leg its voice back.
            if held {
                let _ = self.calls.unhold(&call.account_id, &call.call_id);
            }
            let _ = self
                .calls
                .set_mic_muted(&call.account_id, &call.call_id, false);
            return;
        };
        self.transfer.source_call_id = call.call_id.clone();
        self.transfer.consultation_call_id = Some(consultation);
        // The hold is ours: it is taken off again when the
        // consultation is over or the transfer failed.
        self.transfer.source_held = held;
        // A new consultation has not been handed to the server yet.
        self.transfer.refer_sent = false;
        self.status = format!("Consultation to {target}…");
    }

    /// The consultation is over: there is nothing left to transfer to.
    ///
    /// The transferee destination can end the consultation itself —
    /// it hangs up, it cancels, or the call fails with an error code —
    /// and then the popup must not keep offering a transfer that
    /// cannot work. The C++ does the same: when the consultation call
    /// dies, it closes the popup, unholds the original call and clears
    /// the consult state (`_cleanupConsult` in `Dialer.qml`).
    ///
    /// The original leg comes **off hold**: the hold was ours, put
    /// there for the consultation, and the user is talking to that peer
    /// again.
    ///
    /// Unless the REFER has already gone out. Then the transfer is the
    /// **server's**: it was told to take the consultation over, and it
    /// reports how that went over the NOTIFY (RFC 3515 §3.4). The
    /// consultation dying is what the server does when it bridges —
    /// or what the target does when it gives up — and either way the
    /// server is the one who says how it went. The hold stays on until
    /// then: taking it off now would put the user's voice back on the
    /// old peer's line while the server is bridging.
    fn consultation_ended(&mut self) {
        let refer_sent = self.transfer.refer_sent;
        self.transfer.consultation_call_id = None;
        self.transfer.open = false;
        if refer_sent {
            self.status =
                "The consultation ended — the server has the transfer and will say how it went."
                    .to_string();
            return;
        }
        // The original leg comes **off hold**: the hold was ours, put
        // there for the consultation, and the user is talking to that
        // peer again.
        self.release_the_held_source();
        self.status = "The consultation ended — the transfer was called off.".to_string();
    }

    /// Take the original leg off hold.
    ///
    /// The hold is **ours**: we put the leg on hold so the user would
    /// not hear the old peer while the consultation was up. So we are
    /// the ones who take it off again — when the consultation is over,
    /// or when the transfer failed and the call stays up (§5.6).
    fn release_the_held_source(&mut self) {
        if !self.transfer.source_held {
            return;
        }
        self.transfer.source_held = false;
        let source = self.transfer.source_call_id.clone();
        if let Some(call) = self.call_views.get(&source).cloned() {
            let _ = self.calls.unhold(&call.account_id, &call.call_id);
            let _ = self
                .calls
                .set_mic_muted(&call.account_id, &call.call_id, false);
        }
    }

    /// Send the REFER that points at the consultation (§5.6).
    ///
    /// The consultation does **not** have to be answered. It has to be
    /// **up** — ringing is enough — because the transfer is completed
    /// by the **server**: it is told to take the consultation over, it
    /// holds the transfer, and it bridges when the target answers.
    ///
    /// That is what the user asked for: hear the target ring, press
    /// "Complete transfer", and let the PBX do the rest.
    fn complete_attended_transfer(&mut self, call: &CallView) {
        let Some(consultation) = self.transfer.consultation_call_id.clone() else {
            return;
        };
        // The consultation has to be **up**: a REFER that points at a
        // call that is over is a transfer that cannot work. The peer
        // answers it with a failure, and §5.6 takes the original leg
        // down with it — so the user would lose the call they were
        // in.
        let state = self.consultation_state(&consultation);
        match state {
            ConsultationState::Ended => {
                self.status =
                    "The consultation is over — there is nothing to transfer.".to_string();
                return;
            }
            ConsultationState::Dialling => {
                // The target has not rung yet, so the server has not
                // named the call and cannot be told to take it over.
                self.status = "The target has not rung yet — wait for the ringback.".to_string();
                return;
            }
            ConsultationState::Ringing | ConsultationState::Answered => {}
        }
        match self
            .calls
            .transfer_attended(&call.account_id, &call.call_id, &consultation)
        {
            Ok(()) => {
                self.transfer.open = false;
                // The transfer is the server's now: it reports how it
                // went over the NOTIFY.
                self.transfer.refer_sent = true;
                self.status = if state == ConsultationState::Ringing {
                    "Transferring — the server will connect you when they answer.".to_string()
                } else {
                    "Transferring…".to_string()
                };
            }
            Err(e) => self.status = format!("The transfer did not start: {e}"),
        }
    }

    /// Whether the transfer can be completed now.
    ///
    /// The consultation has to be **up**: a transfer that points at a
    /// call that is over cannot work, and one that points at a call
    /// that has not rung yet cannot be **found** by the server — the
    /// `Replaces` names the dialog by the Call-ID and the two tags
    /// (RFC 3891 §3.1), and the peer's tag arrives with the `180
    /// Ringing`.
    ///
    /// So the transfer can be completed once the target **rings** — the
    /// user does not have to wait for the answer, and the server
    /// completes it when the target answers.
    fn can_complete_transfer(&self, consultation_call_id: &str) -> bool {
        matches!(
            self.consultation_state(consultation_call_id),
            ConsultationState::Ringing | ConsultationState::Answered
        )
    }

    /// Give the consultation up (§5.6).
    ///
    /// The consultation is our own leg: leaving it up would hold the
    /// microphone for a call the user has already left. The original
    /// leg comes off hold — the user is talking to it again.
    fn cancel_transfer(&mut self) {
        let source = self.transfer.source_call_id.clone();
        if let Some(consultation) = self.transfer.consultation_call_id.take() {
            if let Some(call) = self.call_views.get(&source).cloned() {
                let _ = self.calls.hangup(&call.account_id, &consultation);
                // The original call gets its voice back.
                let _ = self.calls.unhold(&call.account_id, &call.call_id);
                let _ = self
                    .calls
                    .set_mic_muted(&call.account_id, &call.call_id, false);
            }
        }
        self.transfer.open = false;
        self.transfer.source_held = false;
        self.status = "The transfer was cancelled.".to_string();
    }

    /// The calls, in the order they arrived.
    fn calls(&self) -> Vec<CallView> {
        self.call_order
            .iter()
            .filter_map(|id| self.call_views.get(id).cloned())
            .collect()
    }

    /// The state of an account's registration.
    fn registration_state(&self, account_id: &str) -> &RegistrationState {
        self.states
            .get(account_id)
            .unwrap_or(&RegistrationState::Idle)
    }

    /// The selected account, if there is one.
    fn selected_account(&self) -> Option<&Account> {
        self.selected.and_then(|i| self.accounts.get(i))
    }

    /// The call the panel is showing.
    fn active_call(&self) -> Option<&CallView> {
        let id = self.active_call_id.as_ref()?;
        self.call_views.get(id)
    }

    /// The call the incoming-call modal is for.
    ///
    /// §5.7: the modal is for a call that is ringing and has not been
    /// answered yet.
    fn incoming_call(&self) -> Option<&CallView> {
        self.call_views.values().find(|call| {
            call.direction == Some(Direction::Incoming)
                && !call.ended
                && (call.state == "ringing" || call.state.is_empty())
        })
    }

    /// The forwarding rule of an account, if it has one.
    ///
    /// The rule is read from the account — the same place the editor
    /// writes it — and it is pushed into the live session when the
    /// account is saved. What the account says and what the session
    /// does are the same thing, because the push is what happens on
    /// **Save**.
    fn forward_rule_of(&self, account_id: &str) -> Option<ForwardRule> {
        let account = self
            .accounts
            .iter()
            .find(|account| account.id == account_id)?;
        let rule = ForwardRule::of(
            &account.forward_to,
            Duration::from_secs(u64::from(account.forward_delay_sec)),
        );
        rule.is_on().then_some(rule)
    }

    /// Put an account's forwarding rule into its live session.
    ///
    /// The session is what answers the call, so the rule has to be
    /// there — and it has to be there **now**, not at the next
    /// registration: the user pressed Save.
    fn push_forward_rule(&self, account: &Account) {
        let Some(session) = self.sessions.get(&account.id) else {
            // The account is not registered: there is no session to
            // put the rule in, and the session that is made when it
            // registers reads the rule from the account itself.
            return;
        };
        session.set_forward(ForwardRule::of(
            &account.forward_to,
            Duration::from_secs(u64::from(account.forward_delay_sec)),
        ));
    }

    /// Set an account's status, and do what the status means.
    ///
    /// The status is the **id** of one of the user's statuses, and the
    /// statuses are the same for every account: a state of the user is
    /// a state of the user, not a state of one account.
    ///
    /// Setting it does three things, and they happen together:
    ///
    /// * the status the account was in is **left**, and its **stop
    ///   script** runs — the capture that was started when the agent
    ///   became ready is stopped here;
    /// * the **capture starts**: the new status's **start script**
    ///   runs, if the trigger says so;
    /// * the **action** runs — the dial that tells the PBX, or the
    ///   query that tells the CRM. It runs every time the status is
    ///   set, even the one the account is already in: a user who wants
    ///   to tell the PBX twice presses the button twice.
    fn set_account_status(&mut self, account_id: &str, status_id: &str) {
        let Some(index) = self.accounts.iter().position(|a| a.id == account_id) else {
            return;
        };
        // A status that is not in the list is not a status: the
        // account goes back to the default one.
        let definition = match self.config.status(status_id) {
            Some(definition) => definition.clone(),
            None => {
                tracing::warn!(
                    status = %status_id,
                    "the status is not one of the user's; using the default one"
                );
                self.config.default_status()
            }
        };
        // The status the account was in, and whether this is a
        // change: an account that is set the status it is already in
        // has not left it.
        let previous_id = self.accounts[index].status.trim().to_string();
        let previous = self.config.status(&previous_id).cloned();
        let changed = previous_id != definition.id;

        let mut account = self.accounts[index].clone();
        account.status = definition.id.clone();

        // The status is saved first: it is what the user set, and it is
        // theirs whatever the hook does.
        match AccountStore::new(&self.db).upsert(&account) {
            Ok(saved) => {
                self.accounts[index] = saved.clone();
                // The editor shows the status too, so the form does not
                // go back to the old one.
                if let Some(draft) = self.edit_accounts.get_mut(&account.id) {
                    draft.status = definition.id.clone();
                }
                self.status = format!("{} is {}.", account.label, definition.name);
            }
            Err(e) => {
                self.status = format!("The status was not saved: {e}");
                return;
            }
        }

        let account = self.accounts[index].clone();

        // The status it was in is left: the capture stops.
        if changed {
            if let Some(previous) = previous {
                self.run_stop_script(&account, &previous);
            }
        }

        // The capture starts — and the trigger says when: every time
        // the status is set, or only when it becomes active.
        let starts = match definition.script_trigger {
            EnterTrigger::Set => true,
            EnterTrigger::Enter => changed,
        };
        if starts {
            self.run_start_script(&account, &definition);
        }

        // And the action runs: the softphone tells the PBX.
        self.run_status_action(&account, &definition);
    }

    /// The status with this id.
    ///
    /// The statuses are the user's, and an account may be in one that
    /// is not in the list — the user deleted it, or the settings file
    /// was edited by hand. The account is then in the default status,
    /// which is what a phone is in when nobody has said otherwise.
    fn status_of(&self, id: &str) -> StatusDefinition {
        self.config
            .status(id)
            .cloned()
            .unwrap_or_else(|| self.config.default_status())
    }

    /// The name of the account with this id.
    ///
    /// The history says which account a call was on, because two
    /// accounts of the same person are two accounts, and a call the
    /// user cannot place is a call they cannot account for.
    ///
    /// An account that is gone — the user removed it — is a dash: the
    /// call is still in the history, and the account it was on is not
    /// there to be named.
    fn account_name_of(&self, account_id: &str) -> String {
        self.accounts
            .iter()
            .find(|account| account.id == account_id)
            .map(account_name)
            .unwrap_or_else(|| "—".to_string())
    }

    /// Add a status of the user's own.
    ///
    /// It starts with no name and an id that says nothing: the id is
    /// made from the name, and the name is what the user types.
    fn add_status(&mut self) {
        let taken: Vec<String> = self
            .config
            .statuses
            .iter()
            .map(|status| status.id.clone())
            .collect();
        self.config.statuses.push(StatusDefinition::new("", &taken));
        self.save_settings();
        self.status = "A status of your own — give it a name.".to_string();
    }

    /// Take a status away.
    ///
    /// The statuses that come with the app stay: they are what an
    /// account falls back to, and a list without "Ready" is a list
    /// whose accounts are all in a state that is not there.
    fn remove_status(&mut self, index: usize) {
        if self
            .config
            .statuses
            .get(index)
            .is_some_and(StatusDefinition::is_built_in)
        {
            return;
        }
        self.config.statuses.remove(index);
        self.save_settings();
        self.status =
            "The status is gone — the accounts that were in it are in the default one.".to_string();
    }

    /// Do what the status's **action** says.
    ///
    /// This is the app's own business: the dial that tells the PBX
    /// that the agent is ready, the query that tells the CRM, the
    /// plugin that is not there yet.
    fn run_status_action(&mut self, account: &Account, definition: &StatusDefinition) {
        let action = definition.enter_action();
        self.run_hook(account, &action, "the action");
    }

    /// The way back to the app for the background actions.
    ///
    /// The report comes on the channel, and the window is woken: a
    /// script that took thirty seconds has something to say, and the
    /// status line has to say it without waiting for the next poll.
    fn reporter(&self) -> action::Reporter {
        action::Reporter::new(self.action_updates_tx.clone(), self.wake.clone())
    }

    /// Run the **start script** of a status: the capture that begins
    /// when the agent becomes ready.
    ///
    /// It runs on a thread of its own, because the interface thread
    /// never waits for anything (§3), and it is the user's own command
    /// — the app does not know what a capture is.
    fn run_start_script(&mut self, account: &Account, definition: &StatusDefinition) {
        let command = definition.start_command();
        if command.is_empty() {
            return;
        }
        action::spawn_script(command, &account.label, self.reporter());
        self.status = format!("Starting the capture for {}.", account.label);
    }

    /// Run the **stop script** of a status: the capture that ends when
    /// the agent stops being ready.
    fn run_stop_script(&mut self, account: &Account, definition: &StatusDefinition) {
        let command = definition.stop_command();
        if command.is_empty() {
            return;
        }
        action::spawn_script(command, &account.label, self.reporter());
        self.status = format!("Stopping the capture for {}.", account.label);
    }

    /// Do what a hook says.
    ///
    /// Four kinds, and two of them are the app's own business:
    ///
    /// * **dial a code** — DTMF if a call is up on the account, a call
    ///   to the code otherwise;
    /// * **a script** and **an HTTP query** — they run on a thread of
    ///   their own, because the interface thread never waits for
    ///   anything (§3);
    /// * **a plugin** — stored and shown, and not run: §8 of the brief
    ///   puts the plugin host out of scope, and a plugin that pretends
    ///   to work is worse than one that says it is not there yet.
    fn run_hook(&mut self, account: &Account, action: &StatusAction, what: &str) {
        match action {
            StatusAction::None => {}
            StatusAction::Dial(code) => {
                let code = code.trim();
                if code.is_empty() {
                    return;
                }
                // A call that is up on this account: the code goes out
                // as DTMF on it.
                let up = self
                    .calls()
                    .into_iter()
                    .find(|call| call.account_id == account.id && !call.ended);
                match up {
                    Some(call) => {
                        for digit in code.chars() {
                            let digit = digit.to_string();
                            if let Err(e) =
                                self.calls
                                    .send_dtmf(&call.account_id, &call.call_id, &digit)
                            {
                                self.status =
                                    format!("Could not send {digit} to {}: {e}", call.peer);
                                return;
                            }
                        }
                        self.status = format!("Sent {code} to {}.", call.peer);
                    }
                    None => {
                        // No call is up: the code is called.
                        let _ = self.place_call_on(account, code);
                    }
                }
            }
            StatusAction::Script(_) | StatusAction::Http { .. } => {
                action::spawn(action, &account.label, self.reporter());
                self.status = format!("Running {what} for {}.", account.label);
            }
            StatusAction::Plugin(name) => {
                self.status = format!(
                    "The plugin {name} is not there yet — the plugin host is out of scope."
                );
            }
        }
    }

    /// Do what the stop scripts say when the app closes.
    ///
    /// An account that is in a status when the app closes has left it:
    /// the capture that was started when the agent became ready has to
    /// stop, and it has to stop **before** the process goes — otherwise
    /// it is left running with nobody watching it.
    ///
    /// The script is therefore waited for, but only for a short while,
    /// so a command that hangs cannot keep the window from closing.
    ///
    /// And then the accounts are put back into the status the app
    /// starts from, so that the next morning begins in a known state.
    fn leave_everything(&mut self) {
        let accounts = self.accounts.clone();
        for account in accounts {
            let Some(definition) = self.config.status(&account.status).cloned() else {
                continue;
            };
            let command = definition.stop_command();
            if command.is_empty() {
                continue;
            }
            action::spawn_script_and_wait(command, action::LEAVE_DEADLINE);
        }

        self.restore_account_statuses();
    }

    /// Put every account back into the status the app starts from.
    ///
    /// The reset is **silent**: the action of the status does not run,
    /// and its start script does not run either. The app is closing —
    /// the capture of the status that is being left has already stopped
    /// — and a capture that starts on the way out is a capture nobody
    /// asked for.
    ///
    /// Nothing happens when the user has not chosen a status: every
    /// account then keeps the status it was in, and the next start
    /// begins where the last one ended.
    fn restore_account_statuses(&mut self) {
        let Some(definition) = self.config.restore_target().cloned() else {
            return;
        };
        for index in 0..self.accounts.len() {
            let mut account = self.accounts[index].clone();
            if account.status == definition.id {
                continue;
            }
            account.status = definition.id.clone();
            match AccountStore::new(&self.db).upsert(&account) {
                Ok(saved) => self.accounts[index] = saved,
                Err(e) => {
                    tracing::warn!(error = %e, "the status was not restored");
                }
            }
        }
    }

    /// Run the start scripts that are waiting for the app to start.
    ///
    /// A status whose trigger is **only when it becomes active** is
    /// active when the app opens with the account already in it: the
    /// capture starts by itself, and the agent does not have to press
    /// anything.
    ///
    /// The script of a status whose trigger is **every time it is set**
    /// does not run here: the status was not set, the account was
    /// already in it.
    fn arm_startup_scripts(&mut self) {
        let accounts = self.accounts.clone();
        for account in accounts {
            let Some(definition) = self.config.status(&account.status).cloned() else {
                continue;
            };
            if definition.script_trigger != EnterTrigger::Enter {
                continue;
            }
            if !definition.has_start_script() {
                continue;
            }
            self.run_start_script(&account, &definition);
        }
    }

    /// Load the selected account into the editor.    ///
    /// The draft is loaded **once**: a form left half-typed in one
    /// account is still there when the user comes back to it, and it
    /// is never written to another account.
    ///
    /// The group of the selected account opens with it, and the others
    /// fold away: the account the app is on is the one the user is
    /// working on, and a group that stays folded away when the account
    /// is picked is a group the user has to unfold before they can do
    /// anything. The other groups fold too — otherwise adding an
    /// account would leave the page as long as it was, which is the
    /// thing M6.8 fixed.
    fn load_selected(&mut self) {
        if let Some(account) = self.selected_account().cloned() {
            self.edit_accounts
                .entry(account.id.clone())
                .or_insert_with(|| Draft::from_account(&account));
            self.open_groups.clear();
            self.open_groups.insert(account.id);
        }
    }

    /// The draft of one account.
    ///
    /// It is loaded from the account the first time the account is
    /// edited.
    fn draft_of(&mut self, account: &Account) -> &mut Draft {
        self.edit_accounts
            .entry(account.id.clone())
            .or_insert_with(|| Draft::from_account(account))
    }

    /// Pick one account, by its id.
    ///
    /// The group of the account opens with it: the account the user
    /// picked is the one they are working on, and a group that stays
    /// folded away when the account is picked is a group the user has
    /// to unfold before they can do anything.
    fn select_account_by_id(&mut self, account_id: &str) {
        let Some(index) = self.accounts.iter().position(|a| a.id == account_id) else {
            return;
        };
        if self.selected != Some(index) {
            self.selected = Some(index);
            // The editor follows the selection, so the form is never
            // stale.
            self.load_selected();
            self.persist_active_account();
        }
        self.open_groups.insert(account_id.to_string());
    }

    /// Write one account's draft back to the store.
    ///
    /// The id and the creation time are kept: the account is the same
    /// one, with different settings.
    fn save_account(&mut self, account_id: &str) {
        let Some(stored) = self
            .accounts
            .iter()
            .find(|account| account.id == account_id)
            .cloned()
        else {
            return;
        };
        let Some(draft) = self.edit_accounts.get(account_id).cloned() else {
            return;
        };

        let mut account = draft.to_account();
        account.id = stored.id.clone();
        account.created_at = stored.created_at;
        account.capture_headers = stored.capture_headers.clone();
        account.crm_preset_id = stored.crm_preset_id.clone();

        match AccountStore::new(&self.db).upsert(&account) {
            Ok(saved) => {
                self.status = format!("Saved account {}.", saved.label);
                self.reload();
                // The draft is the saved one now.
                self.edit_accounts
                    .insert(saved.id.clone(), Draft::from_account(&saved));
                // The lamps follow the account: an extension that was
                // added is watched, and one that was taken out is not.
                if self.registration_state(&stored.id).is_registered() {
                    self.sync_blf(&stored.id);
                }
                // And so does the forwarding rule: it is the rule of a
                // live account that has to change now, not at the next
                // registration.
                self.push_forward_rule(&saved);
            }
            Err(e) => self.status = format!("Could not save the account: {e}"),
        }
    }

    /// Throw one account's edits away and start again from the store.
    fn revert_account(&mut self, account_id: &str) {
        let Some(stored) = self
            .accounts
            .iter()
            .find(|account| account.id == account_id)
            .cloned()
        else {
            return;
        };
        self.edit_accounts
            .insert(stored.id.clone(), Draft::from_account(&stored));
        self.status = "Reverted.".to_string();
    }

    fn register_selected(&mut self) {
        let Some(account) = self.selected_account().cloned() else {
            return;
        };
        self.register_account(&account);
    }

    fn unregister_selected(&mut self) {
        let Some(account) = self.selected_account().cloned() else {
            return;
        };
        self.unregister_account(&account);
    }

    /// Register one account.
    ///
    /// The button is in the account's own group, so it registers
    /// **that** account — not whichever one happens to be picked in the
    /// list on the left.
    fn register_account(&mut self, account: &Account) {
        if account.registrar.trim().is_empty() {
            self.status = "That account has no registrar.".to_string();
            return;
        }
        self.registrations.start(account, self.config.network.port);
        self.status = format!("Registering {}…", account.label);
    }

    /// Unregister one account.
    fn unregister_account(&mut self, account: &Account) {
        self.registrations.stop(&account.id);
        self.states
            .insert(account.id.clone(), RegistrationState::Idle);
        // The lamps go with the registration: there is no session to
        // send a subscription on any more.
        self.unwatch_blf(&account.id);
        self.status = format!("Unregistered {}.", account.label);
    }

    /// Place a call to the number in the dialer.
    fn place_call(&mut self) {
        if self.dial_number.trim().is_empty() {
            self.status = "There is no number to call.".to_string();
            return;
        }
        let target = self.dial_number.trim().to_string();
        self.place_call_to(&target);
    }

    /// Answer the incoming call.
    fn answer_call(&mut self) {
        let Some(call) = self.incoming_call().cloned() else {
            return;
        };
        match self.calls.answer(&call.account_id, &call.call_id) {
            Ok(()) => {
                self.status = "Answered.".to_string();
                // The call the user just answered is the one they are
                // talking to: the other line goes on hold.
                self.hold_the_other_call(&call.account_id, &call.call_id);
            }
            Err(e) => self.status = format!("Could not answer: {e}"),
        }
    }

    /// Decline the incoming call.
    fn decline_call(&mut self) {
        let Some(call) = self.incoming_call().cloned() else {
            return;
        };
        match self.calls.decline(&call.account_id, &call.call_id) {
            Ok(()) => self.status = "Declined.".to_string(),
            Err(e) => self.status = format!("Could not decline: {e}"),
        }
    }

    /// Redirect the call that is ringing to somewhere else.
    ///
    /// A `302 Moved Temporarily`: the caller is told to try the target
    /// instead, and the call is never answered — this is forwarding
    /// without answering.
    fn redirect_call(&mut self, call: &CallView) {
        let target = self.redirect.target.trim().to_string();
        if target.is_empty() {
            self.status = "There is no number to redirect the call to.".to_string();
            return;
        }
        match self
            .calls
            .redirect(&call.account_id, &call.call_id, &target)
        {
            Ok(()) => {
                self.status = format!("Forwarded to {target}.");
                self.redirect.open = false;
                self.redirect.target.clear();
                // The call is over as far as this app is concerned: the
                // caller has been sent somewhere else, and nobody is
                // going to answer this one. The call layer says so as
                // well — the `302` ends the call here, because a moved
                // call is not a call that is hung up, and the peer will
                // not say so.
                //
                // The target goes into the row: a call that was
                // forwarded and a call that was let ring look the same
                // otherwise, and they are not the same thing.
                if let Some(view) = self.call_views.get_mut(&call.call_id) {
                    view.state = "forwarded".to_string();
                    view.forwarded_to = target.clone();
                }
            }
            Err(e) => self.status = format!("Could not forward the call: {e}"),
        }
    }

    /// Hang a call up.
    ///
    /// It hangs up **that** call: hanging up a call in the list must
    /// not take the panel to it. The panel follows the call the user
    /// is looking at, and the user did not ask to look at this one.
    fn hangup(&mut self, call: &CallView) {
        match self.calls.hangup(&call.account_id, &call.call_id) {
            Ok(()) => self.status = "Hanging up…".to_string(),
            Err(e) => self.status = format!("Could not hang up: {e}"),
        }
    }

    /// Put a call on hold.
    ///
    /// The re-INVITE goes out on the runtime and the answer comes back
    /// as an event: the row says *on hold* when the peer has taken it,
    /// and not before.
    fn hold_call(&mut self, call: &CallView) {
        match self.calls.hold(&call.account_id, &call.call_id) {
            Ok(()) => {
                self.status = format!("Holding the call to {}.", call.peer);
                if let Some(view) = self.call_views.get_mut(&call.call_id) {
                    view.hold_requested = true;
                }
            }
            Err(e) => self.status = format!("Could not hold the call: {e}"),
        }
    }

    /// Take a call off the hold.
    fn resume_call(&mut self, call: &CallView) {
        match self.calls.unhold(&call.account_id, &call.call_id) {
            Ok(()) => {
                self.status = format!("Resuming the call to {}.", call.peer);
            }
            Err(e) => {
                self.status = format!("Could not resume the call to {}: {e}", call.peer);
            }
        }
        // The app is not holding this call any more: it asked for the
        // resume, and the peer is the one who says whether it worked.
        // The row still says *on hold* until the peer answers — the
        // state is the peer's news, not the app's.
        if let Some(view) = self.call_views.get_mut(&call.call_id) {
            view.hold_requested = false;
        }
    }

    /// Put the other call of the account on hold.
    ///
    /// Two calls on one line: the one the user is talking to and the
    /// one that is waiting. The waiting one goes on hold — and says so,
    /// with a blinking row, because a call that waits quietly is a call
    /// the user forgets.
    ///
    /// The call that is kept is the one the user just took: the
    /// incoming call they answered, or the one they dialled.
    fn hold_the_other_call(&mut self, account_id: &str, keep: &str) {
        let Some(call) = the_other_call(&self.calls(), account_id, keep) else {
            return;
        };
        // The leg of an attended transfer is held by the transfer
        // itself — it is held so the user does not hear the old peer
        // while the consultation is up. It is not the other line, and
        // it is not ours to hold a second time.
        if self.transfer.source_call_id == call.call_id {
            return;
        }
        // The line has already been told to wait. Asking again would
        // send a second re-INVITE for a hold that is already on its
        // way.
        if self
            .call_views
            .get(&call.call_id)
            .is_some_and(|view| view.hold_requested)
        {
            return;
        }
        // The app's own record of the request. It is set before the
        // request goes out: the request is the app's decision, and the
        // peer's answer is the SIP layer's news.
        if let Some(view) = self.call_views.get_mut(&call.call_id) {
            view.hold_requested = true;
        }
        match self.calls.hold(&call.account_id, &call.call_id) {
            Ok(()) => {
                self.status = format!("The call to {} is on hold.", call.peer);
                tracing::info!(peer = %call.peer, "the other call was put on hold");
            }
            Err(e) => {
                self.status = format!("Could not hold the call to {}: {e}", call.peer);
                tracing::warn!(
                    peer = %call.peer,
                    error = %e,
                    "the other call could not be put on hold"
                );
            }
        }
    }

    /// Hang the active call up.
    fn hangup_call(&mut self) {
        let Some(call) = self.active_call().cloned() else {
            return;
        };
        self.hangup(&call);
    }

    /// Send a DTMF digit on the active call.
    fn send_dtmf(&mut self, digit: &str) {
        let Some(call) = self.active_call().cloned() else {
            return;
        };
        if let Err(e) = self.calls.send_dtmf(&call.account_id, &call.call_id, digit) {
            // The peer is named, so a tone that did not go out says
            // where it was meant for.
            self.status = format!("Could not send the digit to {}: {e}", call.peer);
        }
    }

    /// Mute or unmute the microphone of a call.
    fn set_mic_muted(&mut self, call: &CallView, muted: bool) {
        if let Err(e) = self
            .calls
            .set_mic_muted(&call.account_id, &call.call_id, muted)
        {
            self.status = format!("Could not change the microphone: {e}");
        }
    }

    /// Mute or unmute the speaker of a call.
    fn set_speaker_muted(&mut self, call: &CallView, muted: bool) {
        if let Err(e) = self
            .calls
            .set_speaker_muted(&call.account_id, &call.call_id, muted)
        {
            self.status = format!("Could not change the speaker: {e}");
        }
    }

    /// Set the microphone gain of a call.
    ///
    /// This is what the **peer** hears, and it is a multiplier: 1.0 is
    /// no change and above 1.0 is a preamp.
    fn set_mic_gain(&mut self, call: &CallView, gain: f32) {
        if let Err(e) = self
            .calls
            .set_mic_gain(&call.account_id, &call.call_id, gain)
        {
            self.status = format!("Could not change the microphone volume: {e}");
        }
    }

    /// Set the speaker gain of a call.
    ///
    /// This is what the **user** hears.
    fn set_speaker_gain(&mut self, call: &CallView, gain: f32) {
        if let Err(e) = self
            .calls
            .set_speaker_gain(&call.account_id, &call.call_id, gain)
        {
            self.status = format!("Could not change the speaker volume: {e}");
        }
    }

    /// Set the volume the next call starts with.
    ///
    /// The setting is the default for every call, and it takes effect
    /// at once on the call that is up: a volume that has to be set
    /// again for every call is a volume nobody sets.
    fn set_default_volume(&mut self, microphone: Option<f32>, speaker: Option<f32>) {
        if let Some(gain) = microphone {
            self.config.audio.microphone_volume = gain;
        }
        if let Some(gain) = speaker {
            self.config.audio.speaker_volume = gain;
        }

        // The registrar and the call layer share the settings, so the
        // new default has to be pushed into both.
        let media = media_config_of(&self.config);
        self.calls.set_media_config(media);

        // And the call that is up takes it now.
        if let Some(call) = self.active_call().cloned() {
            if let Some(gain) = microphone {
                self.set_mic_gain(&call, gain);
            }
            if let Some(gain) = speaker {
                self.set_speaker_gain(&call, gain);
            }
        }
    }

    /// Write the settings to disk.
    ///
    /// The knobs call this when the drag ends, not on every step of
    /// it: the file is written on the interface thread, and a drag
    /// that writes a file sixty times a second is a drag that stutters.
    fn save_settings(&mut self) {
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not persist the volume");
        }
    }

    /// The codecs the offer lists, in the order they are preferred.
    ///
    /// The C++ let the user pick a codec per call, and the pick was
    /// kept in the settings file. It is kept here too: the codec is a
    /// property of the softphone, not of one account, and a call page
    /// is no place for a list of them.
    fn set_codecs(&mut self, codecs: Vec<String>) {
        if codecs.is_empty() {
            // A call with no codec has no media at all.
            self.status = "At least one codec has to stay on.".to_string();
            return;
        }
        self.config.media.codecs = codecs;

        // The registrar and the call layer share the settings, so the
        // pick has to be pushed into both.
        let media = media_config_of(&self.config);
        self.calls.set_media_config(media);

        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not persist the codec choice");
        }
    }

    /// The codecs the offer lists, in order.
    fn enabled_codecs(&self) -> Vec<Codec> {
        self.config
            .media
            .codecs
            .iter()
            .filter_map(|name| Codec::from_name(name))
            .collect()
    }

    /// Set the video codecs the offer lists, in order.
    fn set_video_codecs(&mut self, codecs: Vec<String>) {
        if codecs.is_empty() {
            // A call with no video codec has no picture in it.
            self.status = "At least one video codec has to stay on.".to_string();
            return;
        }
        self.config.video.codecs = codecs;
        self.push_video_config();
    }

    /// The video codecs the offer lists, in order.
    fn enabled_video_codecs(&self) -> Vec<qsoftphone_media::VideoCodec> {
        self.config
            .video
            .codecs
            .iter()
            .filter_map(|name| qsoftphone_media::VideoCodec::from_name(name))
            .collect()
    }

    /// Take a video codec out of the offer.
    fn remove_video_codec(&mut self, codec: qsoftphone_media::VideoCodec) {
        let mut codecs = self.enabled_video_codecs();
        codecs.retain(|c| *c != codec);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_video_codecs(names);
    }

    /// Put a video codec back into the offer, at the end.
    fn add_video_codec(&mut self, codec: qsoftphone_media::VideoCodec) {
        let mut codecs = self.enabled_video_codecs();
        if codecs.contains(&codec) {
            return;
        }
        codecs.push(codec);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_video_codecs(names);
    }

    /// Move a video codec up or down in the offer.
    fn move_video_codec(&mut self, codec: qsoftphone_media::VideoCodec, up: bool) {
        let mut codecs = self.enabled_video_codecs();
        let Some(index) = codecs.iter().position(|c| *c == codec) else {
            return;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        };
        let Some(other) = other else {
            return;
        };
        codecs.swap(index, other);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_video_codecs(names);
    }

    /// Turn the camera on or off.
    fn set_video_enabled(&mut self, enabled: bool) {
        self.config.video.enabled = enabled;
        self.push_video_config();
    }

    /// Set the camera the picture comes from.
    fn set_video_source(&mut self, name: String) {
        self.config.video.source = name;
        self.push_video_config();
    }

    /// Take a codec out of the offer.
    fn remove_codec(&mut self, codec: Codec) {
        let mut codecs = self.enabled_codecs();
        codecs.retain(|c| *c != codec);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_codecs(names);
    }

    /// Put a codec back into the offer, at the end.
    fn add_codec(&mut self, codec: Codec) {
        let mut codecs = self.enabled_codecs();
        if codecs.contains(&codec) {
            return;
        }
        codecs.push(codec);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_codecs(names);
    }

    /// Move a codec up or down in the offer.
    fn move_codec(&mut self, codec: Codec, up: bool) {
        let mut codecs = self.enabled_codecs();
        let Some(index) = codecs.iter().position(|c| *c == codec) else {
            return;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            index.checked_add(1)
        };
        let Some(other) = other else {
            return;
        };
        if other >= codecs.len() {
            return;
        }
        codecs.swap(index, other);
        let names: Vec<String> = codecs.iter().map(|c| c.name().to_string()).collect();
        self.set_codecs(names);
    }

    /// The codecs that are not in the offer.
    fn disabled_codecs(&self) -> Vec<Codec> {
        let enabled = self.enabled_codecs();
        Codec::ALL
            .iter()
            .copied()
            .filter(|codec| !enabled.contains(codec))
            .collect()
    }

    /// Set the microphone — and persist it.
    fn set_microphone(&mut self, name: String) {
        self.config.media.microphone = name;
        self.push_media_config();
    }

    /// Set the speaker — and persist it.
    fn set_speaker(&mut self, name: String) {
        self.config.media.speaker = name;
        self.push_media_config();
    }

    /// Push the media settings into the call layer and into the
    /// settings file.
    fn push_media_config(&mut self) {
        let media = media_config_of(&self.config);
        self.calls.set_media_config(media);
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not persist the sound settings");
        }
    }

    /// Push the video settings into the call layer and into the
    /// settings file.
    ///
    /// The same rule as the sound settings: the call layer keeps a
    /// copy, and a copy that is not the one the user has just changed
    /// is a copy that offers the old picture.
    fn push_video_config(&mut self) {
        let video = video_config_of(&self.config);
        self.calls.set_video_config(video);
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not persist the video settings");
        }
    }

    /// The auto-answer settings — into the config, into the call layer
    /// and onto the disk.
    ///
    /// The call layer keeps a copy of the settings, and a copy that is
    /// not the one the user has just changed is a copy that answers the
    /// calls by the old rules. The change is pushed **now**, not at the
    /// next start: a switch the user turns on and forgets about is a
    /// switch that works from tomorrow.
    fn set_auto_answer(&mut self, config: AutoAnswerConfig) {
        self.config.auto_answer = config.clone();
        self.calls.set_auto_answer(config);
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(error = %e, "could not persist the auto-answer settings");
        }
    }

    /// Read the sound card's devices.
    ///
    /// This opens the host and asks it what it has, which takes a
    /// moment — so it happens on the runtime and not on the interface
    /// thread (§3). The devices arrive on a channel and are drained
    /// at the top of the frame.
    fn load_devices(&mut self) {
        if self.devices_loaded {
            return;
        }
        self.devices_loaded = true;

        let sender = self.media_updates_tx.clone();
        let wake = self.wake.clone();
        self.runtime.spawn_blocking(move || {
            let devices = qsoftphone_media::devices();
            let _ = sender.send(MediaUpdate::Devices(devices));
            // The devices are on the channel; the window has to hear
            // about them.
            wake.wake();
        });
    }

    /// Read the cameras of this machine.
    ///
    /// The same rule as the sound card's devices: asking the system
    /// what cameras it has takes a moment, so it happens on the
    /// runtime and not on the interface thread (§3).
    fn load_cameras(&mut self) {
        if self.cameras_loaded {
            return;
        }
        self.cameras_loaded = true;

        let sender = self.media_updates_tx.clone();
        let wake = self.wake.clone();
        self.runtime.spawn_blocking(move || {
            let cameras = qsoftphone_media::cameras();
            let _ = sender.send(MediaUpdate::Cameras(cameras));
            wake.wake();
        });
    }

    /// Whether a call is holding the sound card.
    ///
    /// The sound card is a shared resource: one client at a time. The
    /// echo test and the test sound both open it, and a second client
    /// on the same endpoint is what makes cpal report an overrun — the
    /// audio breaks up.
    ///
    /// A call that has **ended** has given the card back: the media is
    /// released before the call-ended event is published, so by the
    /// time the app knows that a call is over, its microphone and its
    /// speaker are closed. Asking about the *selected* call instead of
    /// a live one would leave the tests broken for the rest of the
    /// session, over a call that is long gone.
    fn sound_card_is_busy(&self) -> bool {
        self.call_views.values().any(|view| !view.ended)
    }

    /// The ringtone the settings name.
    ///
    /// The file is the one the settings name. An empty setting is the
    /// built-in tone — the C++'s own `ringtone.wav`, made here rather
    /// than read from a file, so that a softphone with no ringtone
    /// file still rings.
    fn ringtone_sound(&self) -> qsoftphone_media::Sound {
        let file = self.config.audio.ringtone_file.trim().to_string();
        if file.is_empty() {
            qsoftphone_media::Sound::Ringtone { file: None }
        } else {
            qsoftphone_media::Sound::Ringtone {
                file: Some(std::path::PathBuf::from(file)),
            }
        }
    }

    /// The ringtone for a call on an account.
    ///
    /// The **account's** own file comes first — that is the whole
    /// point of a per-account ringtone: two accounts can be told apart
    /// by the sound that comes for them. Then the app's own file, and
    /// then the built-in tone.
    fn ringtone_sound_for(&self, account_id: &str) -> qsoftphone_media::Sound {
        let account_file = self
            .accounts
            .iter()
            .find(|account| account.id == account_id)
            .map(|account| account.ringtone_file.trim())
            .unwrap_or_default();
        if account_file.is_empty() {
            return self.ringtone_sound();
        }
        qsoftphone_media::Sound::Ringtone {
            file: Some(std::path::PathBuf::from(account_file)),
        }
    }

    /// Start the ringtone for a call that is coming in.
    ///
    /// The C++ plays one too (`RingtonePlayer`): a call that rings and
    /// makes no sound is a call the user does not know about.
    fn start_ringtone(&mut self, call_id: &str, account_id: &str) {
        let sound = self.ringtone_sound_for(account_id);
        let options = self.sound_options(self.config.audio.ringtone_volume);
        self.sound.play(sound, &options);
        self.ringing = Some(call_id.to_string());
    }

    /// Play the ringtone so the user can hear what they picked.
    ///
    /// It goes on like any other ringtone — the button turns into
    /// "Stop" — because the ringtone is a cadence and not a clip.
    fn preview_ringtone(&mut self) {
        let sound = self.ringtone_sound();
        let options = self.sound_options(self.config.audio.ringtone_volume);
        self.sound.play(sound, &options);
    }

    /// Start the ringback for a call that is ringing at the other end.
    ///
    /// The peer's `180 Ringing` carried no SDP, so there is no early
    /// media to hear: the softphone makes its own sound, the way the
    /// C++'s `RingbackPlayer` does — a single 440 Hz tone, a second in
    /// every four.
    fn start_ringback(&mut self, call_id: &str) {
        let options = self.sound_options(self.config.audio.ringback_volume);
        self.sound.play(qsoftphone_media::Sound::Ringback, &options);
        self.ringing = Some(call_id.to_string());
    }

    /// Stop the sound that belongs to a call.
    ///
    /// Only that call's sound: another call ending must not silence the
    /// ringtone of the call that is still ringing.
    fn stop_ringing(&mut self, call_id: &str) {
        if self.ringing.as_deref() == Some(call_id) {
            self.sound.stop();
            self.ringing = None;
        }
    }

    /// How a sound is played: the speaker and the volume.
    fn sound_options(&self, volume: f32) -> qsoftphone_media::SoundOptions {
        let speaker = self.config.media.speaker.trim().to_string();
        qsoftphone_media::SoundOptions {
            speaker: if speaker.is_empty() {
                None
            } else {
                Some(speaker)
            },
            volume,
        }
    }

    /// Play the test sound through the speaker.
    ///
    /// The tone is a third of a second long, and playing it means
    /// opening the device — so it happens on the runtime (§3).
    fn play_test_sound(&mut self) {
        if self.sound_test == SoundTest::Playing {
            return;
        }
        // The sound card is a shared resource: a call is holding the
        // speaker, and a second client on the same endpoint is what
        // makes the audio break up.
        if self.sound_card_is_busy() {
            self.sound_test =
                SoundTest::Failed("a call is up — the sound card is in use.".to_string());
            return;
        }
        let speaker = self.config.media.speaker.clone();
        let speaker = if speaker.trim().is_empty() {
            None
        } else {
            Some(speaker)
        };

        self.sound_test = SoundTest::Playing;
        let sender = self.media_updates_tx.clone();
        let wake = self.wake.clone();
        self.runtime.spawn_blocking(move || {
            let outcome =
                qsoftphone_media::play_test_sound(speaker.as_deref()).map_err(|e| e.to_string());
            let _ = sender.send(MediaUpdate::SoundTest(outcome));
            wake.wake();
        });
    }

    /// Play the microphone back through the speaker.
    ///
    /// The echo test: speak, and hear yourself. It checks the
    /// microphone, the speaker and the two together, and it is the
    /// only test of the sound card that a user can do alone.
    ///
    /// It opens the sound card, so it happens on the runtime (§3).
    fn play_echo_test(&mut self) {
        if self.echo_test == EchoTest::Running {
            return;
        }
        // The sound card is a shared resource: a call is holding the
        // microphone and the speaker, and a second client on the same
        // endpoint is what makes cpal report an overrun.
        //
        // A call that has **ended** does not hold it: the media is
        // released before the call-ended event arrives, so the card is
        // free by the time the app knows the call is over. Asking
        // about the selected call instead of a live one left the test
        // broken for the rest of the session — the user's report.
        if self.sound_card_is_busy() {
            self.echo_test =
                EchoTest::Failed("a call is up — the sound card is in use.".to_string());
            return;
        }

        let microphone = self.config.media.microphone.clone();
        let microphone = if microphone.trim().is_empty() {
            None
        } else {
            Some(microphone)
        };
        let speaker = self.config.media.speaker.clone();
        let speaker = if speaker.trim().is_empty() {
            None
        } else {
            Some(speaker)
        };

        self.echo_test = EchoTest::Running;
        self.echo_started = Some(std::time::Instant::now());
        self.echo_level = 0.0;
        self.echo_peak = 0.0;
        self.status = "The echo test is running — speak now.".to_string();

        // The live level comes on its own channel: it arrives from the
        // capture thread, twenty times a second, and it must not wait
        // for the next frame to be drawn.
        let (level_tx, level_rx) = std::sync::mpsc::channel::<f32>();
        self.echo_levels = Some(level_rx);

        let sender = self.media_updates_tx.clone();
        let wake = self.wake.clone();
        self.runtime.spawn_blocking(move || {
            let outcome = qsoftphone_media::play_echo_test(
                microphone.as_deref(),
                speaker.as_deref(),
                ECHO_SECONDS,
                Some(Box::new(move |level: f32| {
                    // A closed receiver means the app has gone; the
                    // send fails and nothing else happens.
                    let _ = level_tx.send(level);
                })),
            )
            .map_err(|e| e.to_string());
            let _ = sender.send(MediaUpdate::EchoTest(outcome));
            wake.wake();
        });
    }

    /// Take the live level of the microphone, if the echo test is
    /// running.
    ///
    /// The level is what tells a live microphone from a dead one: if
    /// the user speaks and the bar does not move, the microphone is not
    /// working, and no amount of waiting will change that.
    fn poll_echo_level(&mut self) {
        let Some(receiver) = &self.echo_levels else {
            return;
        };
        while let Ok(level) = receiver.try_recv() {
            self.echo_level = level;
            if level > self.echo_peak {
                self.echo_peak = level;
            }
        }
    }

    /// Give up on the echo test if the sound card does not come back.
    ///
    /// The test runs on its own thread, so a sound card that never
    /// answers cannot freeze the window — but the button would sit at
    /// "Listening…" for ever, which looks like a frozen app. This says
    /// what happened instead.
    fn check_echo_test_deadline(&mut self) {
        let Some(started) = self.echo_started else {
            return;
        };
        if self.echo_test != EchoTest::Running {
            return;
        }
        if started.elapsed() < ECHO_DEADLINE {
            return;
        }
        self.echo_test = EchoTest::Failed(
            "the sound card did not answer — the test was given up on.".to_string(),
        );
        self.status = "The echo test did not finish.".to_string();
    }

    /// Drain what the background actions have to say.
    ///
    /// A script and an HTTP query run on a thread of their own (§3),
    /// and what they say arrives here. The user is told what happened,
    /// in a sentence, on the status line.
    fn drain_actions(&mut self) {
        while let Ok(report) = self.action_updates.try_recv() {
            match report.result {
                Ok(message) => self.status = format!("{}: {message}", report.account),
                Err(error) => self.status = format!("{}: {error}", report.account),
            }
        }
    }

    /// Drain what the background media work has to say.
    fn drain_media(&mut self) {
        while let Ok(update) = self.media_updates.try_recv() {
            match update {
                MediaUpdate::Devices(devices) => {
                    self.devices = devices;
                    self.devices_loaded = true;
                }
                MediaUpdate::Cameras(cameras) => {
                    self.cameras = cameras;
                    self.cameras_loaded = true;
                }
                MediaUpdate::SoundTest(Ok(())) => {
                    self.sound_test = SoundTest::Done;
                    self.status = "The test sound has been played.".to_string();
                }
                MediaUpdate::SoundTest(Err(error)) => {
                    self.sound_test = SoundTest::Failed(error.clone());
                    self.status = format!("The test sound could not be played: {error}");
                }
                MediaUpdate::EchoTest(Ok(report)) => {
                    let text = echo_report_text(&report);
                    self.echo_test = EchoTest::Done {
                        text: text.clone(),
                        speaker: report.speaker.clone(),
                    };
                    self.echo_started = None;
                    self.echo_levels = None;
                    self.status = text;
                }
                MediaUpdate::EchoTest(Err(error)) => {
                    self.echo_test = EchoTest::Failed(error.clone());
                    self.echo_started = None;
                    self.echo_levels = None;
                    self.status = format!("The echo test could not be run: {error}");
                }
            }
        }
    }

    /// Drain what the file dialog has to say.
    ///
    /// The dialog is the operating system's own window and it is open
    /// on a thread of its own, so its answer arrives here like every
    /// other event from outside egui (§3).
    fn drain_picker(&mut self) {
        while let Some(picked) = self.picker.take() {
            match picked {
                Picked::File { target, path } => self.apply_picked_file(target, path),
                Picked::Cancelled { .. } => {
                    self.status = "No file was chosen.".to_string();
                }
                Picked::Failed { target, error } => {
                    tracing::warn!(target = ?target, error = %error, "the file cannot be used");
                    self.status = format!("That file cannot be used as a ringtone: {error}");
                }
            }
        }
    }

    /// Open the file dialog for a ringtone.
    ///
    /// The dialog opens where the ringtone it is replacing lives, so
    /// the user is already in the folder the file is in.
    fn browse_for(&mut self, target: Target) {
        let start_in = self.ringtone_directory(&target);
        if !self.picker.open(target, start_in) {
            self.status = "The file dialog is already open.".to_string();
            return;
        }
        self.status = "Pick a WAV file…".to_string();
    }

    /// Where the dialog should open.
    ///
    /// The folder the current ringtone is in — or nothing at all, which
    /// leaves the dialog where the operating system puts it.
    fn ringtone_directory(&self, target: &Target) -> Option<std::path::PathBuf> {
        let current = match target {
            Target::AppRingtone => self.config.audio.ringtone_file.clone(),
            Target::AccountRingtone { account_id } => self
                .accounts
                .iter()
                .find(|account| &account.id == account_id)
                .map(|account| account.ringtone_file.clone())
                .unwrap_or_default(),
        };
        let current = current.trim();
        if current.is_empty() {
            return None;
        }
        let path = std::path::Path::new(current);
        let directory = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()?.to_path_buf()
        };
        directory.is_dir().then_some(directory)
    }

    /// Take the file the user picked.
    ///
    /// The app's own ringtone is written to the settings file at once.
    /// An account's ringtone goes into the **editor**, like every other
    /// field of it: the account is saved when the user says so.
    fn apply_picked_file(&mut self, target: Target, path: std::path::PathBuf) {
        let file = path.to_string_lossy().to_string();
        match target {
            Target::AppRingtone => {
                self.config.audio.ringtone_file = file.clone();
                self.save_settings();
                self.status = format!("The ringtone is now {file}.");
                tracing::info!(file = %file, "the ringtone file was picked");
            }
            Target::AccountRingtone { account_id } => {
                // The account may have been removed while the dialog
                // was open — the user can close a group behind it.
                let Some(account) = self
                    .accounts
                    .iter()
                    .find(|account| account.id == account_id)
                    .cloned()
                else {
                    self.status =
                        "The account was removed while the dialog was open — pick the file again."
                            .to_string();
                    return;
                };
                // The file goes into **this** account's draft. Every
                // account has a draft of its own, so the file cannot
                // land in another account's form.
                self.draft_of(&account).ringtone_file = file.clone();
                self.status = format!("Picked {file}. Save the account to keep it.");
                tracing::info!(account_id = %account_id, file = %file, "the account's ringtone file was picked");
            }
        }
    }

    /// Put the app's ringtone back to the built-in one.
    ///
    /// The C++ has the same button, and it is only there when there is
    /// something to reset: a ringtone that is already the default has
    /// nothing to reset.
    fn reset_app_ringtone(&mut self) {
        self.config.audio.ringtone_file.clear();
        self.save_settings();
        self.status = "The ringtone is back to the built-in tone.".to_string();
    }

    /// Remember the selected account in the settings file.
    fn persist_active_account(&mut self) {
        let id = self
            .selected
            .and_then(|i| self.accounts.get(i))
            .map(|a| a.id.clone());
        if id == self.config.active_account_id {
            return;
        }
        self.config.active_account_id = id.clone();
        if let Err(e) = self.config.save(&self.paths.config_file()) {
            tracing::warn!(
                account_id = id.as_deref().unwrap_or_default(),
                error = %e,
                "could not persist the active account"
            );
        }
    }

    fn reload(&mut self) {
        match AccountStore::new(&self.db).list() {
            Ok(mut accounts) => {
                // An account in a status that is not in the list is in
                // the default one: the list of statuses is the user's
                // and may have grown one back.
                for account in &mut accounts {
                    if self.config.status(&account.status).is_none() {
                        account.status = self.config.default_status().id;
                    }
                }
                self.accounts = accounts;
                if self.selected.is_some_and(|i| i >= self.accounts.len()) {
                    self.selected = (!self.accounts.is_empty()).then_some(0);
                }
            }
            Err(e) => self.status = format!("Could not load accounts: {e}"),
        }
    }

    fn add_account(&mut self) {
        if self.new_account.label.trim().is_empty()
            && self.new_account.user.trim().is_empty()
            && self.new_account.registrar.trim().is_empty()
        {
            self.status = "An account needs at least a label, a user or a registrar.".to_string();
            return;
        }
        let account = self.new_account.to_account();
        match AccountStore::new(&self.db).upsert(&account) {
            Ok(stored) => {
                self.status = format!("Saved account {}.", stored.label);
                self.new_account = Draft {
                    transport: "udp".to_string(),
                    ..Default::default()
                };
                self.reload();
                self.selected = self.accounts.iter().position(|a| a.id == stored.id);
                self.load_selected();
                // The new account is the one the user is working on,
                // so its group is open on the account page.
                self.open_groups.insert(stored.id.clone());
                self.persist_active_account();
                // The form closes again: a form that stays open after
                // the account is saved is a form that gets the same
                // account saved twice.
                self.add_account_form = AddAccountForm::Close;
            }
            Err(e) => self.status = format!("Could not save the account: {e}"),
        }
    }

    fn delete_selected(&mut self) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(account) = self.accounts.get(index).cloned() else {
            return;
        };
        match AccountStore::new(&self.db).delete(&account.id) {
            Ok(true) => {
                self.status = format!("Removed account {}.", account.label);
                self.registrations.stop(&account.id);
                self.states.remove(&account.id);
                self.unwatch_blf(&account.id);
                // The account is gone: its draft and its group go with
                // it, or the page would keep a form for an account
                // that is not there any more.
                self.edit_accounts.remove(&account.id);
                self.open_groups.remove(&account.id);
                self.reload();
                self.load_selected();
            }
            Ok(false) => self.status = "That account was already gone.".to_string(),
            Err(e) => self.status = format!("Could not remove the account: {e}"),
        }
    }
}

impl QSoftphoneApp {
    /// Everything the app does between two frames — visible or not.
    ///
    /// eframe splits the work of a frame in two: [`eframe::App::logic`]
    /// runs for a window that is **hidden**, and only
    /// [`eframe::App::ui`] waits for a window that is on the screen.
    ///
    /// That split is the whole answer to "the app is in the tray and
    /// nothing happens". An app in the tray is a hidden window, and a
    /// hidden window is given the logic and nothing else — so the
    /// events are drained **here**, the lamps keep their state, the
    /// icon says what the app is doing, and a call that comes in asks
    /// for the window back.
    ///
    /// The picture itself is drawn by [`QSoftphoneApp::draw`], which
    /// is the other half of the same frame.
    pub fn think(&mut self, ctx: &egui::Context) {
        // Point the wake at the window.
        //
        // The callback is egui's own "draw again": it may be called
        // from any thread, and it is what the registration, the calls
        // and the workers use to say "there is something new".
        //
        // It is armed here and not in the drawing: a window that is
        // hidden is not drawn, and a wake that was never armed is a
        // wake that never wakes.
        if !self.wake_armed {
            self.wake_armed = true;
            let ctx = ctx.clone();
            // The **root** window is asked for, and not "the window
            // that is being drawn": the call bar is a window of its
            // own, and a wake that landed on it would leave the app's
            // own window asleep.
            self.wake.set(move || {
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            });
        }

        // Ask to be drawn again.
        //
        // The poll is the safety net: something that changes without
        // saying so — a lamp, a timer, a state that was written by
        // another thread — is still noticed, just later. A second is
        // enough for that, and it costs a hundredth of what the old
        // ten-a-second poll cost.
        //
        // The echo test is on its own thread, but it still has to be
        // given up on if the sound card never answers, and its level
        // has to be picked up while it runs. The level meter moves, so
        // while the echo test runs the window is drawn faster. A tenth
        // of a second is too slow for a bar.
        self.check_echo_test_deadline();
        self.poll_echo_level();
        ctx.request_repaint_after(self.repaint_interval());

        // §3: the UI reads cached state; the network events arrive on
        // a channel and are drained here.
        self.drain_registrations();
        self.drain_calls();
        self.drain_history();
        self.drain_messages();
        self.drain_media();
        self.drain_actions();
        self.drain_picker();

        // The tray: what the user asked for in it, the close button,
        // and what the icon says.
        self.drain_tray(ctx);
        self.handle_the_close(ctx);
        self.paint_the_tray();

        // The call bar: what the user did in it, and whether it is on
        // the screen.
        //
        // The bar's window is asked for in **every** frame — a viewport
        // that is not asked for again is thrown away — and the window
        // is made in the first one, hidden, so that it is there when
        // the call comes in.
        self.drain_the_call_bar(ctx);
        self.sync_the_call_bar(ctx);
        self.call_bar.show(ctx);
    }

    /// Draw one frame.
    ///
    /// This is the whole UI. It is a separate method from
    /// [`eframe::App::ui`] so that a test can drive it headlessly —
    /// egui does not need a window to lay the widgets out.
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        // How long the app took to get to its first frame.
        //
        // "It starts slowly" is a complaint that needs a number
        // behind it: the window is not up until the first frame is
        // drawn, and everything before it — the database, the settings,
        // the font, the graphics device — is part of the wait.
        if !self.first_frame_drawn {
            self.first_frame_drawn = true;
            if let Some(started) = STARTED.get() {
                tracing::info!(
                    millis = started.elapsed().as_millis(),
                    "the first frame was drawn"
                );
            }
        }

        // Ask to be drawn again.
        //
        // egui only draws when something asks it to, and the things
        // that change in this app all arrive from **outside** egui:
        // the registration, the calls, the media, the history. Those
        // producers wake the window themselves (§3) — the wake is
        // installed by [`QSoftphoneApp::think`], on the first tick —
        // so the window is drawn when there is something to draw, and
        // not ten times a second when there is not.
        //
        // The poll that is left is the safety net: something that
        // changes without saying so — a lamp, a timer, a state that
        // was written by another thread — is still noticed, just later.
        // A second is enough for that, and it costs a hundredth of
        // what the old ten-a-second poll cost.
        //
        // The echo test is on its own thread, but it still has to be
        // given up on if the sound card never answers, and its level
        // has to be picked up while it runs. The level meter moves, so
        // while the echo test runs the window is drawn faster. A tenth
        // of a second is too slow for a bar.
        self.check_echo_test_deadline();
        self.poll_echo_level();

        // The page keeps the new-account form in view while it settles,
        // and it settles over a few frames — so the window is drawn
        // faster while it is doing that too.
        let poll = self.repaint_interval();
        ui.ctx().request_repaint_after(poll);

        if !self.theme_applied {
            self.theme_applied = true;
            let visuals = if self.config.ui.theme.eq_ignore_ascii_case("light") {
                egui::Visuals::light()
            } else {
                egui::Visuals::dark()
            };
            ui.ctx().set_visuals(visuals);
        }

        // The header. One line: who we are and whether we are
        // registered. Everything else is a page.
        egui::Panel::top("header").exact_size(32.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                let account = self.selected_account().cloned();
                let title = match &account {
                    Some(account) => {
                        let name = if account.label.is_empty() {
                            account.user.clone()
                        } else {
                            account.label.clone()
                        };
                        format!("{name} · {}@{}", account.user, account.registrar)
                    }
                    None => "No account".to_string(),
                };
                ui.label(egui::RichText::new(title).strong().size(15.0));

                ui.separator();
                let state = account
                    .as_ref()
                    .map(|account| self.registration_state(&account.id).summary())
                    .unwrap_or_default();
                ui.label(state);

                // The registration button lives next to the state it
                // changes. A softphone that needs a trip through a
                // settings form before it can register is a softphone
                // nobody uses.
                if let Some(account) = account {
                    if self.registration_state(&account.id).is_registered() {
                        if ui.button("Unregister").clicked() {
                            self.unregister_selected();
                        }
                    } else if ui.button("Register").clicked() {
                        self.register_selected();
                    }
                }
            });
        });

        // The status line. It lives at the top of the page rather than
        // in a panel of its own: the panels are for the page, and a
        // message has to be where the eye already is.
        egui::Panel::left("accounts")
            .resizable(true)
            .default_size(230.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("ACCOUNTS").strong().size(11.0));
                ui.separator();

                // Set when the user picks a different account; applied
                // once the account list's borrow has ended.
                let mut pending_select: Option<usize> = None;
                // And when the user picks a different status for one of
                // them: the account and the status it is put into.
                let mut pending_status: Option<(String, String)> = None;

                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.accounts.is_empty() {
                        ui.weak("No accounts yet.");
                    }
                    for (index, account) in self.accounts.iter().enumerate() {
                        let label = if account.label.is_empty() {
                            account.user.clone()
                        } else {
                            account.label.clone()
                        };
                        let text = if label.is_empty() {
                            format!("(unnamed #{index})")
                        } else {
                            label
                        };
                        let badge = self.registration_state(&account.id).badge();
                        let text = if badge.is_empty() {
                            text
                        } else {
                            format!("{text} {badge}")
                        };
                        // The account's own number.
                        //
                        // Two accounts that are both called "104" are
                        // two accounts the user cannot tell apart, and
                        // a number is a name they can both say out
                        // loud. It is the same number as the one in
                        // the title of the account's group.
                        let text = format!("{}  {text}", index + 1);
                        let selected = self.selected == Some(index);
                        ui.horizontal(|ui| {
                            // The account's status, and the button
                            // that changes it.
                            //
                            // The lamp comes **first**, the way the
                            // lamps of the Busy Lamp Field do below:
                            // a lamp that is pushed off the edge of the
                            // panel is a lamp nobody can click, and
                            // this one is the button the status is
                            // picked with. The account's name is what
                            // gives way when the row is too narrow.
                            //
                            // The list says where every account is at
                            // a glance, and the status is picked here:
                            // the statuses are the user's own and the
                            // list of them is one click away, so the
                            // account the user is looking at is the
                            // account they change.
                            let status = self.status_of(&account.status);
                            let mut picked: Option<String> = None;
                            ui.menu_button(status_lamp(&status), |ui| {
                                for definition in &self.config.statuses {
                                    if ui
                                        .selectable_label(
                                            definition.id == account.status,
                                            &definition.name,
                                        )
                                        .clicked()
                                    {
                                        picked = Some(definition.id.clone());
                                    }
                                }
                            });
                            if let Some(id) = picked {
                                pending_status = Some((account.id.clone(), id));
                            }
                            if ui.selectable_label(selected, text).clicked() {
                                pending_select = Some(index);
                            }
                        });
                    }
                });

                if let Some(index) = pending_select {
                    self.selected = Some(index);
                    // The editor follows the selection, so the form is
                    // never stale — and the group of the account the
                    // user picked opens with it.
                    self.load_selected();
                    self.persist_active_account();
                }

                // The status is set after the list is let go of: the
                // account is saved and the hook runs, and both of them
                // need the app.
                if let Some((account_id, status_id)) = pending_status {
                    self.set_account_status(&account_id, &status_id);
                }

                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("+ Add").clicked() {
                        self.view = View::Account;
                        // The form is at the bottom of the account page,
                        // and the page is longer than a short window:
                        // the button opens the form rather than making
                        // the user go and find it.
                        self.add_account_form = AddAccountForm::Open;
                        // And the page keeps it in view while the page
                        // settles.
                        self.add_form_scroll = 30;
                    }
                    if ui.button("Remove").clicked() {
                        self.delete_selected();
                    }
                });

                // The messages that are waiting for **us** — above the
                // lamps, because they are about this account and the
                // lamps are about other people.
                self.draw_waiting_panel(ui);

                // The Busy Lamp Field, **below the accounts**: the lamps
                // of the extensions this account watches.
                //
                // They are here and not on the call page because they
                // are not about a call — they are about the people, and
                // they are worth looking at while nothing is happening.
                self.draw_blf_panel(ui);
            });

        egui::CentralPanel::default().show(ui, |ui| {
            // Three pages, one line to switch between them.
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(self.view == View::Call, "Call")
                    .clicked()
                {
                    self.view = View::Call;
                }
                if ui
                    .selectable_label(self.view == View::History, "History")
                    .clicked()
                {
                    self.view = View::History;
                    self.history
                        .query(&self.history_query, self.history_direction);
                }
                // The unread count is on the tab itself: a message that
                // came in while the user was on another page has to say
                // so where the user is looking.
                let messages_label = if self.message_unread > 0 {
                    format!("Messages ({})", self.message_unread)
                } else {
                    "Messages".to_string()
                };
                if ui
                    .selectable_label(self.view == View::Messages, messages_label)
                    .clicked()
                {
                    self.view = View::Messages;
                    self.message_service.refresh();
                }
                if ui
                    .selectable_label(self.view == View::Account, "Account")
                    .clicked()
                {
                    self.view = View::Account;
                }
                if ui
                    .selectable_label(self.view == View::Settings, "Settings")
                    .clicked()
                {
                    self.view = View::Settings;
                }
                ui.separator();
                ui.label(egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).small());
            });
            ui.separator();

            // The status line: one line, always visible, so a message
            // never gets pushed off the bottom of the window.
            ui.label(
                egui::RichText::new(&self.status)
                    .small()
                    .color(egui::Color32::GRAY),
            );
            ui.add_space(4.0);

            match self.view {
                View::Call => self.draw_calls(ui),
                View::History => self.draw_history(ui),
                View::Messages => self.draw_messages(ui),
                View::Account => self.draw_account(ui),
                View::Settings => self.draw_settings(ui),
            }
        });

        // The incoming-call modal.
        //
        // §5.7: it must not be closable by the user — no close button,
        // no click-outside-to-dismiss, no Esc. Only Answer and Decline
        // end it. `egui::Modal` has no window chrome, and the
        // backdrop's response is deliberately not used.
        if let Some(call) = self.incoming_call().cloned() {
            let who = if call.caller_id.is_empty() {
                call.peer.clone()
            } else {
                call.caller_id.clone()
            };
            egui::Modal::new(egui::Id::unique("incoming_call")).show(ui.ctx(), |ui| {
                ui.set_width(260.0);
                ui.heading("Incoming call");
                ui.label(who);
                if !call.dialed_number.is_empty() {
                    ui.weak(format!("Dialled: {}", call.dialed_number));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Answer").clicked() {
                        self.answer_call();
                    }
                    if ui.button("Decline").clicked() {
                        self.decline_call();
                    }
                    // The button is called "Forward" and not
                    // "Transfer" because the call page already has a
                    // button called "Transfer" that does something
                    // else — a transfer hands the call to a third
                    // party, and this sends the caller somewhere else.
                    // Two buttons with the same name and different
                    // meanings are a trap.
                    //
                    // The RFC's word for the mechanism is *redirect*: it
                    // is a `302 Moved Temporarily`. The PBX's word for
                    // what the user does is *forward*, and that is the
                    // word the user asked for.
                    if ui.button("Forward").clicked() {
                        self.redirect.open = true;
                    }
                });

                // The forward: where the call should go instead.
                //
                // A `302 Moved Temporarily` — the caller is told to try
                // somewhere else, and the call is never answered. It is
                // inside the incoming-call modal on purpose: a second
                // popup on top of a popup that cannot be closed is a
                // popup the user cannot get out of.
                if self.redirect.open {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label("Forward to");
                    ui.text_edit_singleline(&mut self.redirect.target);
                    ui.horizontal(|ui| {
                        if ui.button("Forward").clicked() {
                            self.redirect_call(&call);
                        }
                        if ui.button("Cancel").clicked() {
                            self.redirect.open = false;
                            self.redirect.target.clear();
                        }
                    });
                    ui.weak(
                        "The caller is told to try this number instead. The call is not answered.",
                    );
                }
            });
        }

        // The transfer popup (§5.6).
        //
        // It is a popup for the same reason the incoming call is: the
        // transfer is three steps and the button that finishes it must
        // not be somewhere the user can lose. Inline on the call row
        // it was below the fold, and it vanished the moment the
        // consultation dialled — because the consultation became the
        // active call, and the panel followed the active call.
        //
        // Escape closes it, but not while a consultation is in flight:
        // closing it then would leave the consultation leg up with
        // nobody able to reach it. This is the C++'s rule
        // (`closePolicy: Popup.NoAutoClose` in consult mode).
        if self.transfer.open {
            let source_call_id = self.transfer.source_call_id.clone();
            egui::Modal::new(egui::Id::unique("transfer")).show(ui.ctx(), |ui| {
                ui.set_width(380.0);
                self.draw_transfer_popup(ui, &source_call_id);
            });
            if self.transfer.consultation_call_id.is_none()
                && ui
                    .ctx()
                    .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                self.transfer.open = false;
            }
        }
    }

    /// The call page: the dialer, and the calls.
    fn draw_calls(&mut self, ui: &mut egui::Ui) {
        // The dialer. It is the first thing on the page, because it is
        // what the window is mostly for.
        let registered = self
            .selected_account()
            .is_some_and(|account| self.registration_state(&account.id).is_registered());

        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Number").strong());
            let number = &mut self.dial_number;
            ui.add(
                egui::TextEdit::singleline(number)
                    .hint_text("6666")
                    .desired_width(200.0),
            );

            let disabled = !registered || number.trim().is_empty();
            if ui
                .add_enabled(
                    !disabled,
                    egui::Button::new("Call").min_size(egui::vec2(70.0, 0.0)),
                )
                .clicked()
            {
                self.place_call();
            }
        });
        if !registered {
            ui.weak("Register the account before it can call.");
        }

        // The keypad, in the middle of the page.
        //
        // It is between the number card and the calls, as the C++ has
        // it (`src/ui/Dialer.qml`): the number is above it, the calls
        // are below, and the keypad is where the eye already is. In
        // the corner of the window it was in a corner, hard to find
        // and half off the screen.
        ui.add_space(10.0);
        let gap = ui.spacing().item_spacing.x;
        let width = 3.0 * KEYPAD_BUTTON.x + 2.0 * gap;
        let spacer = ((ui.available_width() - width) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(spacer);
            self.draw_keypad(ui);
        });
        ui.add_space(6.0);

        ui.label(egui::RichText::new("CALLS").strong().size(11.0));
        ui.separator();

        // **Only the calls that are up.**
        //
        // A finished call belongs to the history, and the history has
        // its own page: listing it here as well meant the section was
        // full of rows nobody could do anything with, and the space
        // went to what had already happened instead of to what is
        // happening. A call leaves this list when it is hung up.
        let calls: Vec<CallView> = self
            .calls()
            .into_iter()
            .filter(|call| !call.ended)
            .collect();
        if calls.is_empty() {
            ui.weak("No calls up.");
            return;
        }
        for call in calls {
            self.draw_call(ui, call);
            ui.separator();
        }
    }

    /// The keypad.
    ///
    /// The C++ has one keypad, always on the dialer page, and it does
    /// both jobs: it dials the number when the app is idle and it
    /// sends the DTMF tones during a call. This is the same keypad in
    /// the same place — the middle of the page, between the number
    /// card and the calls, where the eye is.
    ///
    /// The digits are the C++'s: `*` and `#` are there for the
    /// feature codes a PBX puts in front of a call.
    fn draw_keypad(&mut self, ui: &mut egui::Ui) {
        // While a call is up, the keypad sends the tones; otherwise it
        // dials the number.
        let in_call = self
            .active_call()
            .is_some_and(|call| call.state == "connected");

        ui.vertical(|ui| {
            for row in [
                ["1", "2", "3"],
                ["4", "5", "6"],
                ["7", "8", "9"],
                ["*", "0", "#"],
            ] {
                ui.horizontal(|ui| {
                    for digit in row {
                        if ui
                            .add(egui::Button::new(digit).min_size(KEYPAD_BUTTON))
                            .clicked()
                        {
                            if in_call {
                                self.send_dtmf(digit);
                            } else {
                                self.dial_number.push_str(digit);
                            }
                        }
                    }
                });
            }
        });
    }

    /// One call, in the call list.
    fn draw_call(&mut self, ui: &mut egui::Ui, call: CallView) {
        let who = if call.caller_id.is_empty() {
            call.peer.clone()
        } else {
            call.caller_id.clone()
        };
        let arrow = match call.direction {
            Some(Direction::Incoming) => "←",
            Some(Direction::Outgoing) => "→",
            None => "·",
        };
        let active = self.active_call_id.as_deref() == Some(call.call_id.as_str());

        // A call that is on hold **blinks**.
        //
        // The row is the only place the user looks when something is
        // wrong with a call, and a row that says *on hold* in the same
        // grey as everything else is a row nobody sees. The blink is
        // the notification: it says *there is a call here that is
        // waiting*, without taking the eye off the call the user is
        // talking to.
        let held = call.state == "onhold";
        let blink = held && blink_now(ui.input(|input| input.time));

        ui.horizontal(|ui| {
            let label = egui::RichText::new(format!("{arrow}  {who}"));
            let label = if blink {
                label.color(egui::Color32::from_rgb(231, 176, 60))
            } else if held {
                label.color(egui::Color32::GRAY)
            } else {
                label
            };
            if ui.selectable_label(active, label).clicked() {
                self.active_call_id = Some(call.call_id.clone());
                // The user picked this call: the panel stays on it,
                // even when another call is answered.
                self.active_pinned = true;
                // A call that is on hold comes **back** when the user
                // presses its line: the line is the button, and a line
                // that waits is a line the user picks.
                //
                // The other line waits for it, the way it does when a
                // call is answered (M6.23): two lines that talk at
                // once is a call nobody can follow.
                if call.state == "onhold" {
                    self.hold_the_other_call(&call.account_id, &call.call_id);
                    self.resume_call(&call);
                }
            }
            ui.label(if held {
                "on hold".to_string()
            } else {
                call.state.clone()
            });
            if !call.dialed_number.is_empty() {
                ui.weak(format!("dialled {}", call.dialed_number));
            }
            if !call.digit.is_empty() {
                ui.weak(format!("digit {}", call.digit));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !call.ended && ui.button("Hang up").clicked() {
                    self.hangup(&call);
                }
                // The hold.
                //
                // The button is there for the call that is up, and it
                // says what it will do: *Hold* while the call is
                // talking and *Resume* while it is waiting.
                if !call.ended && call.state == "connected" && ui.button("Hold").clicked() {
                    self.hold_call(&call);
                }
                if !call.ended && held && ui.button("Resume").clicked() {
                    self.resume_call(&call);
                }
            });
        });

        // The transfer banner (§5.6). It belongs to the call that is
        // being transferred, not to the call the user happens to be
        // looking at.
        if !call.transfer_status.is_empty() {
            ui.label(
                egui::RichText::new(&call.transfer_status)
                    .small()
                    .color(transfer_status_colour(call.transfer_progress)),
            );
        }

        // The keypad belongs to the call the user is looking at, and
        // only while it is up.
        if active && call.state == "connected" {
            // What the media is doing. The call is connected in SIP;
            // whether it carries a voice is a separate question, and
            // the answer belongs on the screen.
            let status = self.calls.media_status(&call.account_id, &call.call_id);
            let (summary, mic_muted, speaker_muted) = match &status {
                Some(status) => (status.summary(), status.mic_muted, status.speaker_muted),
                None => ("Media: not negotiated.".to_string(), false, false),
            };
            ui.label(
                egui::RichText::new(summary)
                    .small()
                    .color(egui::Color32::GRAY),
            );

            // The picture.
            let video = self.calls.video_status(&call.account_id, &call.call_id);
            let frame = self.calls.video_frame(&call.account_id, &call.call_id);
            draw_video_panel(
                ui,
                video.as_ref(),
                frame.as_deref(),
                &mut self.video_texture,
            );

            // The levels.
            //
            // "There is no sound" is not a diagnosis. A call has two
            // directions and three places a thing can go wrong between
            // the microphone and the ear: the peer may be sending
            // silence, our microphone may be picking up nothing, or the
            // audio may be arriving and never reaching the speaker.
            // The numbers say which.
            if let Some(status) = &status {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Peer")
                            .small()
                            .color(egui::Color32::GRAY),
                    );
                    // The bar is the level as it is now; the numbers
                    // beside it are where it got to.
                    draw_level_meter(ui, status.incoming_level, status.incoming_peak, 140.0, true);
                    ui.label(
                        egui::RichText::new(format!(
                            "peaks: peer {} · you {} · speaker {}",
                            level_text(status.incoming_peak),
                            level_text(status.outgoing_peak),
                            level_text(status.played_peak)
                        ))
                        .small()
                        .color(egui::Color32::GRAY),
                    );
                });
                // The diagnosis gets a space of its own, and that space
                // does not change size. The sentence appears and
                // disappears as the levels move — and a line that
                // changes the height of the page moves every button
                // under it, which is how the transfer field came to
                // jump about while the user was typing into it.
                let diagnosis = silence_diagnosis(status).unwrap_or_default();
                draw_diagnosis(ui, &diagnosis);
            }

            // The mute buttons. A muted microphone still sends RTP —
            // it sends silence — because the peer has to see the
            // stream keep going or it tears the call down.
            ui.horizontal(|ui| {
                let mic = if mic_muted { "Unmute mic" } else { "Mute mic" };
                if ui.button(mic).clicked() {
                    self.set_mic_muted(&call, !mic_muted);
                }
                let speaker = if speaker_muted {
                    "Unmute speaker"
                } else {
                    "Mute speaker"
                };
                if ui.button(speaker).clicked() {
                    self.set_speaker_muted(&call, !speaker_muted);
                }
            });

            // The volume, both ways.
            //
            // The C++ has an in-call volume slider on the dialer's
            // action bar, and this is where it belongs here too: the
            // moment you want to turn it up is while you are talking,
            // and the knob the peer hears is not the knob you hear.
            //
            // The knob shows where the call is now, and the setting is
            // where it starts — so a call whose media has not started
            // yet still shows the volume the user chose.
            let (mic_gain, speaker_gain) = match &status {
                Some(status) => (status.microphone_gain, status.speaker_gain),
                None => (
                    self.config.audio.microphone_volume,
                    self.config.audio.speaker_volume,
                ),
            };
            let mut mic = gain_in_decibels(mic_gain);
            if draw_volume_knob(ui, "Mic", &mut mic, MIN_DB..=MAX_MIC_DB).changed() {
                self.set_mic_gain(&call, gain_from_decibels(mic));
            }
            let mut speaker = gain_in_decibels(speaker_gain);
            if draw_volume_knob(ui, "Speaker", &mut speaker, MIN_DB..=MAX_SPEAKER_DB).changed() {
                self.set_speaker_gain(&call, gain_from_decibels(speaker));
            }

            // The DTMF keypad is in the header, where it is always
            // visible and does double duty: it dials the number when
            // the app is idle and it sends the tones during a call.

            // The transfer (§5.6).
            self.draw_transfer_button(ui, &call);
        }
    }

    /// The transfer button of the call the user is looking at (§5.6).
    ///
    /// It only opens the popup. The transfer itself is not done from
    /// the row: the attended one is three steps, and the button that
    /// finishes it has to be somewhere the user cannot lose — which is
    /// why it is a popup, the way the C++ has it
    /// (`src/ui/Dialer.qml`).
    fn draw_transfer_button(&mut self, ui: &mut egui::Ui, call: &CallView) {
        if ui.button("Transfer").clicked() {
            self.transfer.open = true;
            self.transfer.source_call_id = call.call_id.clone();
            self.transfer.consultation_call_id = None;
            self.transfer.target.clear();
        }
    }

    /// The transfer popup (§5.6).
    ///
    /// Two phases, the C++'s two phases:
    ///
    /// * **input** — name a target and pick the method;
    /// * **consult** — the consultation is dialled, and the transfer is
    ///   completed once the target answers.
    ///
    /// The second phase says what is happening and where it has got
    /// to. A button that is not there is a button the user cannot
    /// find; a button that is there and greyed out, under a sentence
    /// that says why, is one they can.
    fn draw_transfer_popup(&mut self, ui: &mut egui::Ui, source_call_id: &str) {
        let Some(call) = self.call_views.get(source_call_id).cloned() else {
            // The call is gone: there is nothing left to transfer.
            self.transfer.open = false;
            self.transfer.consultation_call_id = None;
            return;
        };

        let consultation = self.transfer.consultation_call_id.clone();
        let feature_code = self.transfer.feature_code;

        match consultation {
            None if feature_code => {
                // The hardware phone's way: the code is typed and the
                // server does the work.
                ui.heading("Transfer by feature code");
                ui.label(
                    "The server does the transfer: the code is typed as DTMF and the PBX \
                     takes over, the way a hardware phone's transfer key works.",
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Code");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.transfer.prefix)
                            .desired_width(60.0)
                            .hint_text("*2"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Number");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.transfer.target)
                            .desired_width(200.0)
                            .hint_text("6666"),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Send the code").clicked() {
                        self.transfer_by_code(&call);
                    }
                    if ui.button("Cancel").clicked() {
                        self.transfer.feature_code = false;
                    }
                });
            }
            None => {
                ui.heading("Transfer call to");
                ui.horizontal(|ui| {
                    ui.label("Number");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.transfer.target)
                            .desired_width(200.0)
                            .hint_text("6666"),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Blind transfer").clicked() {
                        self.transfer_blind(&call);
                    }
                    if ui.button("Attended transfer").clicked() {
                        self.start_consultation(&call);
                    }
                    if ui.button("PBX feature code").clicked() {
                        self.transfer.feature_code = true;
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.transfer.open = false;
                    }
                });
            }
            Some(consultation_call_id) => {
                let state = self.consultation_state(&consultation_call_id);
                if state == ConsultationState::Ended {
                    // The consultation is over — the transferee
                    // destination hung up, cancelled, or the call
                    // failed. There is nothing left to transfer to, and
                    // a button that cannot work is a button that must
                    // not be there: pressing it would send a REFER for a
                    // call that is gone, and §5.6 takes the original
                    // leg down with it.
                    ui.heading("The consultation ended");
                    ui.label("The target is not there any more — there is nothing to transfer to.");
                    ui.add_space(6.0);
                    if ui.button("Close").clicked() {
                        self.transfer.open = false;
                    }
                    return;
                }
                ui.heading("Consulting — complete transfer");
                ui.label(consultation_caption(state));
                ui.weak("Original call on hold — the other party cannot hear you.");
                ui.add_space(6.0);
                // The transfer can be completed once the target is
                // **ringing**: the server takes the consultation over
                // and completes the transfer when the target answers.
                // The user does not have to wait for the answer to
                // say "yes, transfer it".
                let can_complete = self.can_complete_transfer(&consultation_call_id);
                ui.horizontal(|ui| {
                    if ui.button("Cancel consultation").clicked() {
                        self.cancel_transfer();
                    }
                    if ui
                        .add_enabled(can_complete, egui::Button::new("Complete transfer"))
                        .clicked()
                    {
                        self.complete_attended_transfer(&call);
                    }
                });
                if !can_complete {
                    // Why the button is not there. A button that cannot
                    // work is a button that must not be there — but the
                    // user has to be told *why*, or the popup looks
                    // broken.
                    ui.label(
                        egui::RichText::new("The transfer can be completed once the target rings.")
                            .small()
                            .color(egui::Color32::GRAY),
                    );
                } else if state == ConsultationState::Ringing {
                    ui.label(
                        egui::RichText::new(
                            "The transfer can be completed now — the server will connect you \
                             when they answer.",
                        )
                        .small()
                        .color(egui::Color32::GRAY),
                    );
                }
            }
        }
    }

    /// How far the consultation of an attended transfer has got.
    ///
    /// The C++ polls the call model for this
    /// (`transferPopup._consultState`); here the call views carry the
    /// same thing.
    ///
    /// A call the app has **no view of** is one it has not heard from
    /// yet — the consultation has just been placed and its first event
    /// is on its way. It is not a consultation that ended: the views
    /// are never thrown away, so a call that is over still has one,
    /// and that one says so.
    fn consultation_state(&self, call_id: &str) -> ConsultationState {
        let Some(view) = self.call_views.get(call_id) else {
            return ConsultationState::Dialling;
        };
        if view.ended {
            return ConsultationState::Ended;
        }
        if view.answered {
            return ConsultationState::Answered;
        }
        match view.state.as_str() {
            "ringing" => ConsultationState::Ringing,
            "connected" => ConsultationState::Answered,
            _ => ConsultationState::Dialling,
        }
    }

    /// The history page: the searchable list of past calls.
    ///
    /// Each row shows the number, how long the call lasted, when it
    /// happened and the SIP status code, and offers a redial (§5.1)
    /// **in the row itself** — the redial is the common case, and
    /// making the user expand a row to find it is a step too many.
    /// The text messages — the conversations on the left, the one that
    /// is open on the right.
    ///
    /// A conversation is a **number**: the messages are grouped by the
    /// peer they are with, and the peer is what the user recognises.
    /// The composer is at the bottom, and **Enter** sends.
    fn draw_messages(&mut self, ui: &mut egui::Ui) {
        // What the server says is waiting.
        //
        // This is the SIP SIMPLE half of the messages: the server tells
        // the app that something is waiting, and the page says so. The
        // count comes from the `message-summary` subscription; the
        // `Messages-Waiting` header says only **that** something is
        // waiting.
        let waiting = self
            .selected_account()
            .and_then(|account| self.message_waiting.get(&account.id))
            .filter(|state| state.waiting)
            .cloned();
        if let Some(state) = waiting {
            ui.colored_label(
                egui::Color32::from_rgb(216, 166, 48),
                waiting_sentence(&state),
            );
        }

        // The conversations.
        egui::Panel::left("conversations")
            .resizable(true)
            .default_size(210.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("CONVERSATIONS").strong().size(11.0));
                ui.separator();
                if self.message_conversations.is_empty() {
                    ui.weak("No messages yet.");
                    return;
                }

                // The rows are moved out, so that the click can be acted
                // on after the borrow ends.
                let conversations = std::mem::take(&mut self.message_conversations);
                let mut picked: Option<String> = None;
                for conversation in &conversations {
                    let selected = self.message_peer.as_deref() == Some(conversation.peer.as_str());
                    let name = if conversation.peer_name.is_empty() {
                        conversation.peer.clone()
                    } else {
                        format!("{} ({})", conversation.peer_name, conversation.peer)
                    };
                    let label = if conversation.unread > 0 {
                        format!("{name}  ({})", conversation.unread)
                    } else {
                        name
                    };
                    if ui.selectable_label(selected, label).clicked() {
                        picked = Some(conversation.peer.clone());
                    }
                    ui.label(
                        egui::RichText::new(&conversation.last_body)
                            .small()
                            .color(egui::Color32::GRAY),
                    );
                    ui.separator();
                }
                self.message_conversations = conversations;

                if let Some(peer) = picked {
                    self.open_the_conversation(&peer);
                }
            });

        // The open conversation — or the box a new one is written in.
        let peer = self.message_peer.clone();
        match peer {
            Some(peer) => {
                ui.horizontal(|ui| {
                    if ui.button("← New").clicked() {
                        self.message_peer = None;
                        self.message_service.close();
                    }
                    let name = self
                        .message_conversations
                        .iter()
                        .find(|c| c.peer == peer)
                        .map(|c| {
                            if c.peer_name.is_empty() {
                                c.peer.clone()
                            } else {
                                format!("{} ({})", c.peer_name, c.peer)
                            }
                        })
                        .unwrap_or_else(|| peer.clone());
                    ui.label(egui::RichText::new(name).strong());
                });
                ui.separator();

                // The messages, oldest first.
                let clock = LocalTime::default();
                let lines = std::mem::take(&mut self.message_lines);
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .max_height(ui.available_height() - 60.0)
                    .show(ui, |ui| {
                        if lines.is_empty() {
                            ui.weak("No messages with this number yet.");
                        }
                        for message in &lines {
                            let colour = if message.is_incoming() {
                                egui::Color32::LIGHT_GRAY
                            } else {
                                egui::Color32::from_rgb(140, 190, 255)
                            };
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(clock.time(message.sent_at))
                                        .small()
                                        .color(egui::Color32::GRAY),
                                );
                                ui.label(egui::RichText::new(&message.body).color(colour));
                            });
                        }
                    });
                self.message_lines = lines;

                // The composer.
                ui.separator();
                let mut send = false;
                ui.horizontal(|ui| {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.message_text)
                            .hint_text("Write a message…")
                            .desired_width(ui.available_width() - 80.0),
                    );
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Send").clicked() || (enter && response.has_focus()) {
                        send = true;
                    }
                });
                if send {
                    self.send_the_message();
                }
            }
            None => {
                ui.weak("Write to a number to start a conversation.");
                ui.separator();
                let mut send = false;
                ui.horizontal(|ui| {
                    ui.label("To:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.message_to)
                            .hint_text("number")
                            .desired_width(120.0),
                    );
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.message_text)
                            .hint_text("Write a message…")
                            .desired_width(ui.available_width() - 200.0),
                    );
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Send").clicked() || (enter && response.has_focus()) {
                        send = true;
                    }
                });
                if send {
                    self.send_the_message();
                }
            }
        }
    }

    /// Expanding a row shows the full URI, the cause and the exact
    /// timestamps.
    ///
    /// The legend above the list says what the marks mean: the rows
    /// use an arrow, a colour and a bare number, and none of those
    /// explain themselves.
    fn draw_history(&mut self, ui: &mut egui::Ui) {
        // The search box and the direction chips.
        ui.horizontal(|ui| {
            let mut query = self.history_query.clone();
            let response = ui.add(
                egui::TextEdit::singleline(&mut query)
                    .hint_text("Search the history…")
                    .desired_width(220.0),
            );
            if response.changed() && query != self.history_query {
                self.history_query = query;
                self.history
                    .query(&self.history_query, self.history_direction);
            }
            ui.separator();
            for (label, direction) in [
                ("All", None),
                ("Incoming", Some(HistoryDirection::Incoming)),
                ("Outgoing", Some(HistoryDirection::Outgoing)),
                ("Missed", Some(HistoryDirection::Missed)),
            ] {
                if ui
                    .selectable_label(self.history_direction == direction, label)
                    .clicked()
                {
                    self.history_direction = direction;
                    self.history
                        .query(&self.history_query, self.history_direction);
                }
            }
        });
        ui.separator();

        // The legend.
        //
        // The rows use an arrow, a colour and a bare number, and a bare
        // "486" in the middle of a line means nothing to anyone who has
        // not read the code. The key is on the page.
        ui.horizontal_wrapped(|ui| {
            let dim = egui::Color32::GRAY;
            for (direction, name) in [
                (HistoryDirection::Outgoing, "outgoing"),
                (HistoryDirection::Incoming, "incoming"),
                (HistoryDirection::Missed, "missed"),
            ] {
                direction_mark(ui, direction);
                ui.label(egui::RichText::new(name).small().color(dim));
            }
            ui.separator();
            for result in [
                CallResult::Completed,
                CallResult::Missed,
                CallResult::Forwarded,
                CallResult::Busy,
                CallResult::NoAnswer,
                CallResult::Rejected,
                CallResult::Failed,
                CallResult::Cancelled,
            ] {
                ui.label(
                    egui::RichText::new(result.label())
                        .small()
                        .color(result_color(result)),
                );
            }
            ui.separator();
            ui.label(
                egui::RichText::new("a bare number is the SIP status code")
                    .small()
                    .color(dim),
            );
        });
        ui.separator();

        let clock = LocalTime::default();
        // The rows are moved out for the drawing, so that the drawing
        // does not hold a borrow of the app while the buttons are
        // acted on.
        let rows = std::mem::take(&mut self.history_rows);
        let mut action: Option<HistoryAction> = None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            // The table.
            //
            // A table, with a header: the rows are read down the
            // columns, and a row of marks with nothing to say what
            // the columns are is not a table. The header is drawn even
            // when there is nothing to put under it: the page is a
            // table, and a table that only appears once it has rows is
            // a list that occasionally grows a header.
            //
            // The cells are placed at rects this code computes, and
            // that is the whole point of drawing the table by hand
            // instead of with a grid: the details of a row are long —
            // the full SIP URI, the exact timestamps — and a grid sizes
            // its columns by what is in them, so the details would
            // widen the table and then have nowhere to go but below the
            // whole thing, where a long history puts them out of sight.
            // With fixed widths the details go **under the row they
            // belong to**, which is what the C++ does
            // (`src/ui/HistoryPanel.qml`: an "Expanded details panel"
            // inside the row, filling its width).
            //
            // The columns, and whether they fit.
            //
            // The widths are fixed, but the table still has to fit the
            // page: a table whose last column hangs off the edge
            // cannot be used, and the button that opens the details
            // lives in that column. When the page is narrow the
            // columns shrink a little, each by the same share, so they
            // keep their proportions and still line up.
            //
            // The page is measured against the **clip** rectangle and
            // not against the available width: inside the scroll area
            // the available width runs past the edge of the window —
            // the panel's own margin is not clipped away — so a table
            // sized against it ends its last column outside the window,
            // and the button that opens the details is one of the
            // buttons that cannot be reached.
            let origin = ui.next_widget_position();
            let page = (ui.clip_rect().max.x - origin.x).max(320.0);

            let wanted = [
                COL_DIR,
                COL_NUMBER,
                COL_ACCOUNT,
                COL_DURATION,
                COL_TIME,
                COL_CODE,
                COL_STATUS,
            ];
            let overhead = COL_GAP * wanted.len() as f32 + COL_ACTIONS;
            let room = (page - overhead).max(160.0);
            let wanted_sum: f32 = wanted.iter().sum();
            let scale = if wanted_sum > room {
                room / wanted_sum
            } else {
                1.0
            };
            let widths = [
                wanted[0] * scale,
                wanted[1] * scale,
                wanted[2] * scale,
                wanted[3] * scale,
                wanted[4] * scale,
                wanted[5] * scale,
                wanted[6] * scale,
            ];

            let gap = COL_GAP;
            let mut x = origin.x;
            for (title, width) in [
                ("dir", widths[0]),
                ("Number", widths[1]),
                ("Account", widths[2]),
                ("Duration", widths[3]),
                ("Time", widths[4]),
                ("code", widths[5]),
                ("status", widths[6]),
            ] {
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(width, ROW_HEIGHT),
                );
                x += width + gap;
                table_cell(ui, rect, |ui| {
                    ui.label(egui::RichText::new(title).strong().size(11.0));
                });
            }
            // The actions have no title: they are not a column of
            // information, they are what you do with the row.
            ui.allocate_space(egui::vec2(0.0, ROW_HEIGHT));

            for record in &rows {
                let expanded = self.history_expanded == Some(record.id);
                let result = classify_result(
                    record.direction,
                    record.sip_code,
                    record.duration_sec,
                    record.answered,
                    &record.hangup_cause,
                    !record.forwarded_to.is_empty(),
                );

                // The number — never the full URI; that is what the
                // details are for. The name, when there is one, goes
                // under it, and a row with a name is two lines high.
                let number = if record.remote_number.is_empty() {
                    record.remote_uri.clone()
                } else {
                    record.remote_number.clone()
                };
                let height = if record.remote_name.is_empty() {
                    ROW_HEIGHT
                } else {
                    ROW_TWO_LINES
                };

                let origin = ui.next_widget_position();
                let mut x = origin.x;

                // Which way the call was going.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[0], height),
                );
                x += widths[0] + gap;
                table_cell(ui, rect, |ui| {
                    direction_mark(ui, record.direction);
                });

                // The number.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[1], height),
                );
                x += widths[1] + gap;
                table_cell(ui, rect, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(egui::Label::new(egui::RichText::new(&number).strong()).truncate());
                        if !record.remote_name.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&record.remote_name)
                                        .small()
                                        .color(egui::Color32::GRAY),
                                )
                                .truncate(),
                            );
                        }
                    });
                });

                // Which account the call was on.
                //
                // Two accounts of the same person are two accounts, and
                // a call the user cannot place is a call they cannot
                // account for: the history says which one it was.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[2], height),
                );
                x += widths[2] + gap;
                let account = self.account_name_of(&record.account_id);
                table_cell(ui, rect, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&account)
                                .small()
                                .color(egui::Color32::GRAY),
                        )
                        .truncate(),
                    );
                });

                // How long it lasted.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[3], height),
                );
                x += widths[3] + gap;
                table_cell(ui, rect, |ui| {
                    ui.label(
                        egui::RichText::new(format_duration(record.duration_sec))
                            .small()
                            .color(egui::Color32::GRAY),
                    );
                });

                // When it happened.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[4], height),
                );
                x += widths[4] + gap;
                table_cell(ui, rect, |ui| {
                    ui.label(
                        egui::RichText::new(clock.time(record.started_at))
                            .small()
                            .color(egui::Color32::GRAY),
                    );
                });

                // The SIP status code.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[5], height),
                );
                x += widths[5] + gap;
                table_cell(ui, rect, |ui| {
                    if record.sip_code != 0 {
                        ui.label(
                            egui::RichText::new(record.sip_code.to_string())
                                .small()
                                .strong(),
                        );
                    } else {
                        ui.label("");
                    }
                });

                // And how it ended.
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x, origin.y),
                    egui::vec2(widths[6], height),
                );
                x += widths[6] + gap;
                table_cell(ui, rect, |ui| {
                    ui.label(
                        egui::RichText::new(result.label())
                            .small()
                            .color(result_color(result)),
                    );
                });

                // The redial, in the row: §5.1. It is the thing
                // people come to the history for.
                //
                // The column is at least as wide as the two buttons
                // need: a button that hangs off the edge of the page
                // cannot be clicked, and that button is the one that
                // opens the details.
                let width = (origin.x + page - x).max(COL_ACTIONS);
                let rect =
                    egui::Rect::from_min_size(egui::pos2(x, origin.y), egui::vec2(width, height));
                table_cell(ui, rect, |ui| {
                    ui.horizontal(|ui| {
                        if ui.small_button("Redial").clicked() {
                            action = Some(HistoryAction::Redial(Box::new(record.clone())));
                        }
                        if ui
                            .small_button(if expanded { "Hide" } else { "Details" })
                            .clicked()
                        {
                            action = Some(HistoryAction::Toggle(record.id));
                        }
                    });
                });
                // The cells were placed by hand, so the cursor has to
                // be moved past the row by hand too.
                ui.allocate_space(egui::vec2(0.0, height));

                // The details, **under the row they belong to**.
                //
                // They were under the whole table, which is the same
                // thing as nowhere: a history with twenty calls put the
                // details of the first row below the twentieth, and the
                // user was told to click a button that did nothing
                // they could see. The C++ expands the details inside
                // the row (`src/ui/HistoryPanel.qml`: an "Expanded
                // details panel" that fills the row's width).
                if expanded {
                    ui.add_space(2.0);
                    ui.indent("details", |ui| {
                        let number = if record.remote_number.is_empty() {
                            record.remote_uri.clone()
                        } else {
                            record.remote_number.clone()
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{} — {}",
                                number,
                                clock.stamp(record.started_at)
                            ))
                            .strong(),
                        );
                        if !record.remote_uri.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("URI: {}", record.remote_uri)).small(),
                            );
                        }
                        if !record.dialed_number.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("Dialled: {}", record.dialed_number))
                                    .small(),
                            );
                        }
                        if !record.forwarded_to.is_empty() {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Forwarded to: {}",
                                    record.forwarded_to
                                ))
                                .small(),
                            );
                        }
                        if !record.account_id.is_empty() {
                            ui.label(egui::RichText::new(format!("Account: {account}")).small());
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "Started: {}",
                                clock.stamp(record.started_at)
                            ))
                            .small(),
                        );
                        if record.ended_at > 0 {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Ended: {}",
                                    clock.stamp(record.ended_at)
                                ))
                                .small(),
                            );
                        }
                        if !record.hangup_cause.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("Cause: {}", record.hangup_cause))
                                    .small(),
                            );
                        }
                    });
                    ui.add_space(2.0);
                }
            }

            // Nothing to put under the header. It goes under the
            // table, not over it: the header is the table's, and it
            // stays there.
            if rows.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(if self.history_query.trim().is_empty() {
                        "No calls yet."
                    } else {
                        "No calls match the search."
                    })
                    .color(egui::Color32::GRAY),
                );
            }
        });

        self.history_rows = rows;

        match action {
            Some(HistoryAction::Toggle(id)) => {
                self.history_expanded = if self.history_expanded == Some(id) {
                    None
                } else {
                    Some(id)
                };
            }
            Some(HistoryAction::Redial(record)) => self.redial(&record),
            None => {}
        }
    }

    /// The account page: the settings and the registration.
    /// The account page.
    ///
    /// It **scrolls**. The editor is taller than a short window — ten
    /// fields, the custom headers, the watched extensions and the form
    /// for another account — and a field that cannot be reached is a
    /// field that does not exist. The settings page scrolls for the
    /// same reason.
    fn draw_account(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("account")
            .show(ui, |ui| self.draw_account_body(ui));
    }

    /// The account page itself.
    ///
    /// Every account is a **group** of its own. The account the user is
    /// working on is open; the others are folded away to their title —
    /// but they keep all their fields, and unfolding one is a click.
    ///
    /// A second account used to have no form at all on this page: the
    /// page showed the selected account and nothing else, so the second
    /// account could not be looked at, let alone changed.
    fn draw_account_body(&mut self, ui: &mut egui::Ui) {
        if self.accounts.is_empty() {
            ui.weak("Select an account, or add one.");
            return;
        }

        // The accounts are copied: a group is drawn for each of them,
        // and the drawing asks the app about the accounts — so the list
        // is read once, up front.
        for (index, account) in self.accounts.clone().into_iter().enumerate() {
            self.draw_account_group(ui, &account, index + 1);
            ui.separator();
        }

        // The form for another account.
        //
        // It opens when the user asks for it: the **+ Add** button in
        // the left panel opens the form and brings it into view. A
        // button that leaves the form folded away at the bottom of a
        // long page is a button that makes the user hunt for the thing
        // it opened — and adding an account is the one thing on this
        // page that has to be easy.
        ui.separator();
        let add_id = ui.make_persistent_id("add_account");
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            add_id,
            false,
        );
        match self.add_account_form {
            AddAccountForm::Open => {
                state.set_open(true);
                state.store(ui.ctx());
            }
            AddAccountForm::Close => {
                state.set_open(false);
                state.store(ui.ctx());
            }
            AddAccountForm::Leave => {}
        }
        self.add_account_form = AddAccountForm::Leave;

        // The header's own rectangle, so the page can scroll to it.
        let mut header_rect: Option<egui::Rect> = None;
        // And the form's own: the whole form is scrolled to, so that
        // its **Add** button is in view too — not only its title.
        let mut body_rect: Option<egui::Rect> = None;
        let mut title_clicked = false;
        {
            let mut header = state.show_header(ui, |ui| {
                // The title folds the form away, like every other
                // title on this page — so it has to be a label that can
                // be clicked.
                let title = ui.add(
                    egui::Label::new(egui::RichText::new("Add another account").strong())
                        .sense(egui::Sense::click()),
                );
                title_clicked = title.clicked();
                header_rect = Some(ui.min_rect());
            });
            // The title folds the form away, like every other title on
            // this page.
            if title_clicked {
                header.toggle();
            }
            header.body_unindented(|ui| {
                let draft = &mut self.new_account;
                ui.label("Label");
                ui.text_edit_singleline(&mut draft.label);
                ui.label("Registrar");
                ui.text_edit_singleline(&mut draft.registrar);
                ui.label("User");
                ui.text_edit_singleline(&mut draft.user);
                ui.label("Password");
                ui.add(egui::TextEdit::singleline(&mut draft.password).password(true));
                ui.horizontal(|ui| {
                    ui.label("Transport");
                    egui::ComboBox::from_id_salt("new_transport")
                        .selected_text(&draft.transport)
                        .show_ui(ui, |ui| {
                            for t in ["udp", "tcp", "tls"] {
                                ui.selectable_value(&mut draft.transport, t.to_string(), t);
                            }
                        });
                });
                // The four settings an account is made with.
                //
                // They are in the form that **makes** the account: a
                // domain, a proxy and the two header names are what the
                // account is, and a form that cannot say them leaves
                // the user to edit the account right after making it.
                ui.label("Domain");
                ui.text_edit_singleline(&mut draft.domain);
                ui.label("Outbound proxy");
                ui.text_edit_singleline(&mut draft.outbound_proxy);
                ui.label("Caller name header");
                ui.text_edit_singleline(&mut draft.caller_id_header);
                ui.label("Dialled number header");
                ui.text_edit_singleline(&mut draft.dialed_number_header);
                if ui.button("Add").clicked() {
                    self.add_account();
                }
                body_rect = Some(ui.min_rect());
            });
        }
        // The page keeps the form in view while the page settles: the
        // account's own group opens at the same time, and it moves the
        // form down as it grows.
        if self.add_form_scroll > 0 {
            self.add_form_scroll -= 1;
            let target = body_rect.or(header_rect);
            if let Some(rect) = target {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
        }

        ui.separator();
        egui::CollapsingHeader::new("Paths").show(ui, |ui| {
            ui.monospace(format!("config  {}", self.paths.config_file().display()));
            ui.monospace(format!("data    {}", self.paths.data_dir().display()));
            ui.monospace(format!("logs    {}", self.paths.log_dir().display()));
        });
    }

    /// One account, as a group.
    ///
    /// The title is the account's number, its name, its server and its
    /// registration state; the body is the account's whole form. The
    /// arrow folds the group away, and the title picks the account —
    /// the lamps in the left panel and the registration follow it.
    fn draw_account_group(&mut self, ui: &mut egui::Ui, account: &Account, number: usize) {
        let id = ui.make_persistent_id(("account_group", account.id.clone()));
        let mut state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        // The app holds the state of the groups, not egui: the account
        // the user picks has to open its group, and a group the user
        // folded away has to stay folded away.
        state.set_open(self.open_groups.contains(&account.id));
        state.store(ui.ctx());

        let selected = self
            .selected_account()
            .is_some_and(|current| current.id == account.id);
        let summary = self.registration_state(&account.id).summary();
        let title = account_name(account);

        let mut title_clicked = false;
        let mut picked_status: Option<String> = None;
        let mut header = state.show_header(ui, |ui| {
            // The account's own number, the same one the list in the
            // left panel gives it.
            ui.label(
                egui::RichText::new(format!("{number}"))
                    .small()
                    .color(egui::Color32::GRAY),
            );
            // The title is a label that can be clicked: the account it
            // names is the account the user is working on.
            let label = ui.add(
                egui::Label::new(egui::RichText::new(title.clone()).strong().size(15.0))
                    .sense(egui::Sense::click()),
            );
            title_clicked = label.clicked();
            if selected {
                ui.label(
                    egui::RichText::new("current")
                        .small()
                        .color(egui::Color32::GRAY),
                );
            }
            if !account.user.trim().is_empty() {
                ui.weak(format!("{} @ {}", account.user, account.registrar));
            }
            ui.weak(&summary);
            // The status, and the button that changes it.
            //
            // It is in the title and not in the body, because the body
            // is folded away: a status that is only visible when the
            // group is open is a status nobody can see.
            //
            // The statuses are the user's own, so the list is the one
            // in the settings — and the same list the button in the
            // accounts list offers.
            let status = self.status_of(&account.status);
            ui.menu_button(status_label(&status), |ui| {
                for definition in &self.config.statuses {
                    if ui
                        .selectable_label(definition.id == account.status, &definition.name)
                        .clicked()
                    {
                        picked_status = Some(definition.id.clone());
                    }
                }
            });
        });

        // The state the user picked is set, and the hook of the status
        // runs with it.
        if let Some(status) = picked_status {
            self.set_account_status(&account.id, &status);
        }

        // The title picks the account, and the account's group opens
        // with it.
        if title_clicked {
            self.select_account_by_id(&account.id);
            header.set_open(true);
        }

        let open = header.is_open();
        header.body_unindented(|ui| self.draw_account_editor(ui, account));

        // What the arrow did is what the app remembers.
        if open {
            self.open_groups.insert(account.id.clone());
        } else {
            self.open_groups.remove(&account.id);
        }
    }

    /// The form of one account: its registration, its ringtone, its
    /// extra headers and the extensions it watches.
    fn draw_account_editor(&mut self, ui: &mut egui::Ui, account: &Account) {
        // The fields.
        //
        // The borrow of the draft ends with this block, so the buttons
        // below can take `&mut self`.
        {
            let draft = self.draft_of(account);
            // The grid is the account's own: every account on the page
            // has one, so the id has to say which account it is.
            egui::Grid::new(("account_editor", account.id.clone()))
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    ui.label("Label");
                    ui.text_edit_singleline(&mut draft.label);
                    ui.end_row();

                    ui.label("Registrar");
                    ui.text_edit_singleline(&mut draft.registrar);
                    ui.end_row();

                    ui.label("User");
                    ui.text_edit_singleline(&mut draft.user);
                    ui.end_row();

                    ui.label("Password");
                    ui.add(egui::TextEdit::singleline(&mut draft.password).password(true));
                    ui.end_row();

                    ui.label("Transport");
                    egui::ComboBox::from_id_salt(("edit_transport", &account.id))
                        .selected_text(&draft.transport)
                        .show_ui(ui, |ui| {
                            for t in ["udp", "tcp", "tls"] {
                                ui.selectable_value(&mut draft.transport, t.to_string(), t);
                            }
                        });
                    ui.end_row();

                    ui.label("Domain");
                    ui.text_edit_singleline(&mut draft.domain);
                    ui.end_row();

                    ui.label("Outbound proxy");
                    ui.text_edit_singleline(&mut draft.outbound_proxy);
                    ui.end_row();

                    ui.label("Caller name header");
                    ui.text_edit_singleline(&mut draft.caller_id_header);
                    ui.end_row();

                    ui.label("Dialled number header");
                    ui.text_edit_singleline(&mut draft.dialed_number_header);
                    ui.end_row();
                });
        }

        // The rest of the account is in groups of its own.
        //
        // A ringtone, a dozen headers and a dozen watched extensions
        // are three times the page — and a page the user cannot get
        // through is a page they stop using. Each group is folded
        // away until it is asked for, and each belongs to the account
        // above it.
        ui.separator();
        egui::CollapsingHeader::new(egui::RichText::new("STATUS").strong().size(11.0))
            .id_salt(("status", &account.id))
            .show(ui, |ui| self.draw_status(ui, account));

        ui.separator();
        egui::CollapsingHeader::new(egui::RichText::new("RING TONE").strong().size(11.0))
            .id_salt(("ring_tone", &account.id))
            .show(ui, |ui| self.draw_ringtone(ui, account));

        ui.separator();
        egui::CollapsingHeader::new(egui::RichText::new("CUSTOM HEADERS").strong().size(11.0))
            .id_salt(("custom_headers", &account.id))
            .show(ui, |ui| self.draw_custom_headers(ui, account));

        ui.separator();
        egui::CollapsingHeader::new(
            egui::RichText::new("WATCHED EXTENSIONS")
                .strong()
                .size(11.0),
        )
        .id_salt(("watched_extensions", &account.id))
        .show(ui, |ui| self.draw_watched_extensions(ui, account));

        ui.separator();
        egui::CollapsingHeader::new(egui::RichText::new("FORWARDING").strong().size(11.0))
            .id_salt(("forwarding", &account.id))
            .show(ui, |ui| self.draw_forwarding(ui, account));

        ui.horizontal(|ui| {
            if ui.button("Save").clicked() {
                self.save_account(&account.id);
            }
            if ui.button("Revert").clicked() {
                self.revert_account(&account.id);
            }
        });

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Registration").strong());
            ui.label(self.registration_state(&account.id).summary());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Unregister").clicked() {
                    self.unregister_account(account);
                }
                if ui.button("Register").clicked() {
                    self.register_account(account);
                }
            });
        });
    }

    /// The account's status.
    ///
    /// The status is picked in the **accounts list** — it is a state of
    /// the user, and the user picks it where the accounts are. What the
    /// status *does* belongs to the status and is set in the settings,
    /// where the statuses live: one hook for "Online", and every
    /// account that is online gets it.
    fn draw_status(&mut self, ui: &mut egui::Ui, account: &Account) {
        let status = self.status_of(&account.status);
        ui.horizontal(|ui| {
            ui.label("Status");
            ui.label(status_label(&status));
            ui.weak("— pick it in the accounts list; what it does is set in the settings.");
        });
    }

    /// The statuses, and what each of them does.
    ///
    /// The list is the **user's**: the three that come with the app
    /// are the start of it, and every one of them — the built-ins
    /// included — can be renamed, recoloured and given a hook.
    ///
    /// The hook is here and not on the account: "Online dials 101" is
    /// one line, and it holds for every account that is online. A hook
    /// on the account would be the same line written down twice, once
    /// for every account the user has.
    fn draw_statuses(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("STATUSES").strong().size(11.0));
        ui.separator();
        ui.weak(
            "The states an account can be put into. Every account uses the same list, and \
             what a status does when it is set is set here.",
        );
        ui.add_space(4.0);

        // A status that is taken out is applied after the loop: a list
        // that is edited while it is walked moves the statuses under
        // the fields that are being typed into.
        let mut remove: Option<usize> = None;
        let mut changed = false;

        // The status the accounts go back into when the app closes.
        //
        // The choice is drawn on a copy and written back, for the same
        // reason the fields of a status are: the list is walked while
        // it is being drawn.
        let mut restore = self.config.restore_status.clone();
        let restore_label = match self.config.restore_target() {
            Some(definition) => definition.name.clone(),
            None => "Keep the status of each account".to_string(),
        };
        ui.horizontal(|ui| {
            ui.weak("Default status after restore");
            egui::ComboBox::from_id_salt("restore_status")
                .selected_text(restore_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut restore,
                        String::new(),
                        "Keep the status of each account",
                    );
                    let statuses = self.config.statuses.clone();
                    for status in statuses {
                        ui.selectable_value(&mut restore, status.id.clone(), status.name);
                    }
                });
        });
        ui.weak(
            "Every account is put back into this status when the app closes, so the next start \
             begins in a known state. Nothing runs on the way out: the capture of the status that \
             is left stops, and nothing starts.",
        );
        if restore != self.config.restore_status {
            self.config.restore_status = restore;
            changed = true;
        }
        ui.add_space(4.0);

        for index in 0..self.config.statuses.len() {
            let original = self.config.statuses[index].clone();
            // The fields are drawn on a copy and written back.
            //
            // A field that is drawn on the status itself is a field
            // that cannot be read while the widget is on it, and a
            // copy is what the widget owns: what the user types lands
            // in the copy, and the copy is what the settings get.
            let mut draft = original.clone();

            ui.horizontal(|ui| {
                // The lamp, in the colour of the status.
                ui.colored_label(status_colour(&draft), "●");
                // The name of the status.
                ui.add(
                    egui::TextEdit::singleline(&mut draft.name)
                        .id_source(("status_name", index))
                        .desired_width(150.0)
                        .hint_text("Ready"),
                );
                // The colour: a word of hex, and the swatches.
                ui.add(
                    egui::TextEdit::singleline(&mut draft.colour)
                        .id_source(("status_colour", index))
                        .desired_width(80.0)
                        .hint_text("#4cc06a"),
                );
                for (hex, (red, green, blue)) in STATUS_PALETTE {
                    let colour = egui::Color32::from_rgb(red, green, blue);
                    if ui
                        .add(
                            egui::Button::new(egui::RichText::new("■").color(colour))
                                .min_size(egui::vec2(16.0, 16.0)),
                        )
                        .clicked()
                    {
                        draft.colour = hex.to_string();
                    }
                }
                // The statuses that come with the app cannot be taken
                // away: they are what an account falls back to.
                if !original.is_built_in() && ui.small_button("×").clicked() {
                    remove = Some(index);
                }
            });

            // The three things a status does: the action of the
            // softphone, the script that starts the capture, and the
            // script that stops it.
            //
            // The action and the start script run **together**: the
            // softphone tells the PBX that the agent is ready, and the
            // capture starts, in the same breath.
            let enter_salt = format!("{index}-action");
            draw_hook(ui, &mut draft.action, &enter_salt, "When set");
            draw_script(
                ui,
                &mut draft.start_script,
                &format!("{index}-start"),
                "Start script",
            );
            draw_script(
                ui,
                &mut draft.stop_script,
                &format!("{index}-stop"),
                "Stop script",
            );

            // When the capture starts: every time the status is set,
            // or only when the state becomes active.
            if !draft.start_script.trim().is_empty() {
                ui.horizontal(|ui| {
                    ui.weak("Trigger");
                    egui::ComboBox::from_id_salt(("status_trigger", index))
                        .selected_text(draft.script_trigger.label())
                        .show_ui(ui, |ui| {
                            for trigger in EnterTrigger::ALL {
                                ui.selectable_value(
                                    &mut draft.script_trigger,
                                    trigger,
                                    trigger.label(),
                                );
                            }
                        });
                });
                ui.weak(trigger_hint(draft.script_trigger));
            }

            if draft != original {
                // The id follows the name while nobody is in the
                // status: an account's row holds the id, and an id
                // that changes under an account is an account that
                // loses its status.
                if draft.name != original.name {
                    let in_use = self
                        .accounts
                        .iter()
                        .any(|account| account.status == original.id);
                    if !in_use {
                        let taken: Vec<String> = self
                            .config
                            .statuses
                            .iter()
                            .filter(|status| status.id != original.id)
                            .map(|status| status.id.clone())
                            .collect();
                        draft.id = StatusDefinition::id_for(&draft.name, &taken);
                    }
                }
                self.config.statuses[index] = draft;
                changed = true;
            }
        }

        if let Some(index) = remove {
            self.remove_status(index);
            changed = true;
        }

        // A status of the user's own.
        if ui.button("+ Add a status").clicked() {
            self.add_status();
            changed = true;
        }
        ui.weak(
            "The three that come with the app cannot be taken away — they are what an \
             account falls back to.",
        );

        if changed {
            self.save_settings();
        }
    }

    /// The WAV file this account rings with.
    ///
    /// It is a group of its own, because it is one field of the many,
    /// and an account's ringtone is the one thing about it that is
    /// used now and then.
    fn draw_ringtone(&mut self, ui: &mut egui::Ui, account: &Account) {
        let picker_open = self.picker.is_open();
        let mut browse = false;
        {
            let draft = self.draft_of(account);
            ui.horizontal(|ui| {
                ui.label("Ringtone file");
                ui.text_edit_singleline(&mut draft.ringtone_file);
                // The same two buttons the settings page has (M6.4):
                // the operating system's own file dialog, and the way
                // back to the app's own ringtone.
                if ui
                    .add_enabled(!picker_open, egui::Button::new("Browse…"))
                    .clicked()
                {
                    browse = true;
                }
                let has_file = !draft.ringtone_file.trim().is_empty();
                if ui
                    .add_enabled(has_file, egui::Button::new("Reset"))
                    .clicked()
                {
                    draft.ringtone_file.clear();
                }
            });
        }
        if browse {
            self.browse_for(Target::AccountRingtone {
                account_id: account.id.clone(),
            });
        }
        ui.weak(
            "A WAV file for this account's calls. Leave it empty for the app's own \
             ringtone.",
        );
    }

    /// The extra headers this account puts on its calls.
    ///
    /// They are the account's own policy, and a policy that lives on
    /// another page is a policy nobody edits.
    fn draw_custom_headers(&mut self, ui: &mut egui::Ui, account: &Account) {
        ui.weak(
            "Extra headers to send on the calls this account makes — a ticket number, \
             a CRM id, the queue.",
        );

        let draft = self.draft_of(account);
        // The row to take out, applied after the loop: the list is
        // borrowed while it is being drawn.
        let mut remove: Option<usize> = None;
        for (index, (name, value)) in draft.custom_headers.iter_mut().enumerate() {
            // Checked before the row is drawn, so the warning is not
            // painted inside the row's own rectangle.
            let trimmed = name.trim().to_string();
            let broken = !trimmed.is_empty() && !is_valid_name(&trimmed);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(name)
                        .id_source((("custom_header_name", index), &account.id))
                        .desired_width(140.0)
                        .hint_text("X-var1"),
                );
                ui.add(
                    egui::TextEdit::singleline(value)
                        .id_source((("custom_header_value", index), &account.id))
                        .desired_width(180.0)
                        .hint_text("value"),
                );
                if ui.button("Remove").clicked() {
                    remove = Some(index);
                }
            });
            if broken {
                ui.label(
                    egui::RichText::new("\"{trimmed}\" is not a header name — it will not go out.")
                        .small()
                        .color(egui::Color32::from_rgb(231, 76, 60)),
                );
            }
        }
        if let Some(index) = remove {
            draft.custom_headers.remove(index);
        }
        if ui.button("+ Add a header").clicked() {
            draft.custom_headers.push((String::new(), String::new()));
        }
    }

    /// The extensions whose lamps this account watches.
    fn draw_watched_extensions(&mut self, ui: &mut egui::Ui, account: &Account) {
        ui.weak(
            "The lamps in the left panel say whether these extensions are free, busy or \
             ringing. Pressing a lamp dials the number in the second column — leave it \
             empty to dial the extension itself.",
        );

        let draft = self.draft_of(account);
        // The row to take out, applied after the loop: the list is
        // borrowed while it is being drawn.
        let mut remove: Option<usize> = None;
        if !draft.blf_extensions.is_empty() {
            ui.horizontal(|ui| {
                ui.weak("Watch");
                ui.add_space(50.0);
                ui.weak("Dial");
            });
        }
        for (index, entry) in draft.blf_extensions.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut entry.watch)
                        .id_source((("blf_watch", index), &account.id))
                        .desired_width(110.0)
                        .hint_text("101"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut entry.dial)
                        .id_source((("blf_dial", index), &account.id))
                        .desired_width(150.0)
                        .hint_text("same as the extension"),
                );
                if ui.button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            draft.blf_extensions.remove(index);
        }
        if ui.button("+ Add an extension").clicked() {
            draft.blf_extensions.push(BlfEntry::default());
        }

        // The pickup.
        //
        // The Yealink way: a prefix and the extension make the number
        // that takes the call over — `**` and `104` make `**104`, and
        // the PBX hands the call that is ringing on 104 to whoever
        // dialled it.
        ui.horizontal(|ui| {
            ui.label("Pick up a call that is ringing:");
            ui.add(
                egui::TextEdit::singleline(&mut draft.blf_pickup_prefix)
                    .id_source((("blf_pickup_prefix",), &account.id))
                    .desired_width(80.0)
                    .hint_text("**"),
            );
            ui.weak("prefix + extension");
        });
        ui.weak(
            "When one of these extensions is ringing, press it in the panel and the app dials \
             the prefix and the extension — **104 — and the call comes here. Leave the prefix \
             empty to turn the pickup off.",
        );
    }

    /// Where this account's calls go.
    ///
    /// The rule is the account's own, and it is a block of its own: it
    /// is two fields that say one thing — every call that comes in goes
    /// here — and a rule the user cannot find is a rule that is never
    /// set.
    ///
    /// The delay is the time the call rings for the user before it is
    /// sent on. **Zero** is the unconditional case: the call is
    /// forwarded the moment it arrives, and the user never hears it.
    fn draw_forwarding(&mut self, ui: &mut egui::Ui, account: &Account) {
        ui.weak(
            "Every call that comes in on this account is sent to the number below — at once, \
             or after it has rung for a while.",
        );

        let draft = self.draft_of(account);
        ui.horizontal(|ui| {
            ui.label("Forward to:");
            ui.add(
                egui::TextEdit::singleline(&mut draft.forward_to)
                    .id_source((("forward_to",), &account.id))
                    .desired_width(130.0)
                    .hint_text("200"),
            );
            ui.label("after");
            ui.add(
                egui::TextEdit::singleline(&mut draft.forward_delay_sec)
                    .id_source((("forward_delay",), &account.id))
                    .desired_width(50.0)
                    .hint_text("0"),
            );
            ui.weak("seconds");
        });
        ui.weak(
            "Zero seconds forwards the call the moment it arrives. Leave the number empty to \
             turn the forwarding off. The call is recorded in the history as **Forwarded**.",
        );
    }

    /// The messages that are waiting, per account.
    ///
    /// This is the SIP SIMPLE half of the messages: the server tells
    /// the app that something is waiting (RFC 3428 §4, RFC 3840), and
    /// the panel says so **where the user is looking** — the lamps
    /// below it are about other people, and this is about us.
    ///
    /// The section is only there when there is something to say. A panel
    /// that says "nothing is waiting" all day is noise.
    fn draw_waiting_panel(&mut self, ui: &mut egui::Ui) {
        // The accounts are copied: the panel asks the app about the
        // state of each of them, and the app cannot be borrowed while
        // it is being asked.
        let rows: Vec<(usize, Account, String)> = self
            .accounts
            .clone()
            .into_iter()
            .enumerate()
            .filter_map(|(index, account)| {
                let state = self.message_waiting.get(&account.id)?;
                if !state.waiting {
                    return None;
                }
                Some((index, account, waiting_label(state)))
            })
            .collect();

        if rows.is_empty() {
            return;
        }

        ui.separator();
        ui.label(egui::RichText::new("MESSAGES").strong().size(11.0));
        for (index, account, label) in rows {
            ui.horizontal(|ui| {
                // The lamp: amber — the colour of the account's "online"
                // status, and the colour of a message that is waiting.
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(
                    rect.center(),
                    5.0,
                    egui::Color32::from_rgb(216, 166, 48),
                );
                number(ui, index + 1);
                ui.label(egui::RichText::new(&account.user).strong());
                ui.colored_label(egui::Color32::from_rgb(216, 166, 48), label);
            });
        }
    }

    /// The Busy Lamp Field: the lamps of the extensions the accounts
    /// watch.
    ///
    /// They are in the left panel, **below the accounts**: the lights
    /// say whether the people are free, and they are worth looking at
    /// while nothing is happening. A lamp that has never been told
    /// anything is grey — a lamp that says "free" when the truth is
    /// "we do not know" is a lamp that lies.
    ///
    /// The rows are the accounts' **watched extensions**, not the live
    /// subscriptions: an extension whose subscription has not been
    /// established is still on the list, and it is still a speed dial.
    /// That is what the list is for — a lamp is a light on a speed
    /// dial.
    ///
    /// Every account's lamps are here, and each row says **whose** lamp
    /// it is — by the account's number, the same number the list of
    /// accounts gives it:
    ///
    /// ```text
    /// ●  1  104  1  busy
    /// ```
    ///
    /// The account's number, the extension, the lamp's own number in
    /// that account's list, and what the lamp says.
    fn draw_blf_panel(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.label(egui::RichText::new("EXTENSIONS").strong().size(11.0));

        // The accounts are copied: the panel asks the app about the
        // lamps of each of them, and the app cannot be borrowed while
        // it is being asked.
        let mut any = false;
        for (account_index, account) in self.accounts.clone().into_iter().enumerate() {
            for (index, entry) in account.blf_extensions.iter().enumerate() {
                let watch = entry.watch.trim().to_string();
                if watch.is_empty() {
                    continue;
                }
                any = true;
                let dial = entry.dial_target().to_string();
                let state = self.blf.state_of(&account.id, &watch);
                ui.horizontal(|ui| {
                    let (r, g, b) = state.colour();
                    let colour = egui::Color32::from_rgb(r, g, b);
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, colour);
                    // Whose lamp this is: the account's own number.
                    number(ui, account_index + 1);
                    // The extension is the button: pressing it dials
                    // the number the account has for it — which is
                    // often not the extension itself — and it dials
                    // from **that** account.
                    //
                    // A lamp that is **ringing** is a call to take
                    // over, and the press dials the pickup number
                    // instead: the user asked for the call, and the
                    // app does not ask for it on its own.
                    if ui.selectable_label(false, &watch).clicked() {
                        self.pick_up_or_call(&account, &watch, &dial, state);
                    }
                    if dial != watch {
                        // The number that is actually dialled, when it
                        // is not the extension.
                        ui.weak(&dial);
                    }
                    // The lamp's own number in this account's list.
                    number(ui, index + 1);
                    // And what it says.
                    ui.colored_label(colour, state.label());
                });
            }
        }

        if !any {
            ui.weak("No extensions are being watched.");
        }
    }

    /// The settings page: the codecs, the sound card and the test
    /// sound.
    ///
    /// These are the things that are not about one call. The call page
    /// had a codec picker, and it was in the wrong place: a codec is
    /// what the softphone speaks, not what one call is — and a list of
    /// three of them in the middle of the dialer is noise.
    fn draw_settings(&mut self, ui: &mut egui::Ui) {
        // The page scrolls.
        //
        // The settings grew — the ringtone and the ringback are on it
        // now — and on a small window the bottom of the page used to
        // fall off the screen. A setting that is out of sight is a
        // setting that does not exist, and the echo test is the one
        // that answers "is my microphone working?".
        egui::ScrollArea::vertical()
            .id_salt("settings")
            .show(ui, |ui| self.draw_settings_body(ui));
    }

    /// The settings themselves.
    ///
    /// The page is drawn inside a scroll area, so it can be as long as
    /// it has to be.
    fn draw_settings_body(&mut self, ui: &mut egui::Ui) {
        // The devices are read on the runtime (§3); ask for them the
        // first time this page is shown.
        self.load_devices();

        ui.label(egui::RichText::new("CODECS").strong().size(11.0));
        ui.separator();
        ui.weak("The offer names these, in this order. The peer picks one of them.");
        ui.add_space(4.0);

        let enabled = self.enabled_codecs();
        for codec in enabled.iter() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(codec.name()).strong());
                ui.weak(codec_note(*codec));
                if ui.small_button("▲").clicked() {
                    self.move_codec(*codec, true);
                }
                if ui.small_button("▼").clicked() {
                    self.move_codec(*codec, false);
                }
                if ui.small_button("×").clicked() {
                    self.remove_codec(*codec);
                }
            });
        }

        let disabled = self.disabled_codecs();
        if !disabled.is_empty() {
            ui.horizontal(|ui| {
                ui.label("Add a codec:");
                let mut choice = disabled[0];
                egui::ComboBox::from_id_salt("add_codec")
                    .selected_text(choice.name())
                    .width(100.0)
                    .show_ui(ui, |ui| {
                        for codec in disabled.iter() {
                            if ui
                                .selectable_label(choice == *codec, codec.name())
                                .clicked()
                            {
                                choice = *codec;
                            }
                        }
                    });
                if ui.button("Add").clicked() {
                    self.add_codec(choice);
                }
            });
        }

        ui.add_space(4.0);
        ui.weak("A PBX has to be told to allow G.722 and Opus: allow=g722,opus on the PJSIP endpoint — and Asterisk has no Opus until its Opus module is built.");
        ui.add_space(10.0);

        ui.label(egui::RichText::new("VOLUME").strong().size(11.0));
        ui.separator();
        ui.weak("What every call starts with. The call page has the knobs that change it while you are talking.");
        ui.add_space(4.0);

        // The microphone, with the preamp.
        let mut mic = gain_in_decibels(self.config.audio.microphone_volume);
        let mic_response = draw_volume_knob(ui, "Microphone", &mut mic, MIN_DB..=MAX_MIC_DB);
        if mic_response.changed() {
            self.set_default_volume(Some(gain_from_decibels(mic)), None);
        }
        // The speaker.
        let mut speaker = gain_in_decibels(self.config.audio.speaker_volume);
        let speaker_response =
            draw_volume_knob(ui, "Speaker", &mut speaker, MIN_DB..=MAX_SPEAKER_DB);
        if speaker_response.changed() {
            self.set_default_volume(None, Some(gain_from_decibels(speaker)));
        }
        // The file is written when the drag ends: writing it on every
        // step of a drag would write it sixty times a second, on the
        // thread that draws the window.
        if mic_response.drag_stopped() || speaker_response.drag_stopped() {
            self.save_settings();
        }
        ui.add_space(4.0);
        ui.weak("Above 0 dB is a preamp: the microphone is turned up, and the room with it.");
        ui.add_space(10.0);

        // The ringtone and the ringback (§5.6's companion: the C++ has
        // a `RingtonePlayer` and a `RingbackPlayer`).
        ui.label(egui::RichText::new("RINGTONE").strong().size(11.0));
        ui.separator();

        // The file and the preview, on one row.
        //
        // The page is a page: a setting that takes a row of its own
        // pushes the rest of the page down, and a page that does not
        // fit in the window is a page with a half of it out of sight.
        //
        // The row carries the field, the **Browse…** button that opens
        // the operating system's own file dialog, and the **Reset**
        // that puts the built-in tone back — the same three the C++
        // has (`SettingsWindow.qml`).
        ui.horizontal(|ui| {
            ui.label("Ringtone file");
            let mut file = self.config.audio.ringtone_file.clone();
            let response = ui.add_sized([200.0, 18.0], egui::TextEdit::singleline(&mut file));
            if response.changed() {
                self.config.audio.ringtone_file = file.trim().to_string();
            }
            if response.lost_focus() {
                self.save_settings();
            }
            // The dialog is a window of its own and it stays up until
            // the user has answered, so the button is greyed out while
            // it is open.
            if ui
                .add_enabled(!self.picker.is_open(), egui::Button::new("Browse…"))
                .clicked()
            {
                self.browse_for(Target::AppRingtone);
            }
            // Reset is only there when there is something to reset.
            let has_file = !self.config.audio.ringtone_file.trim().is_empty();
            if ui
                .add_enabled(has_file, egui::Button::new("Reset"))
                .clicked()
            {
                self.reset_app_ringtone();
            }
            // The preview: hear it without making a call.
            let playing = self.sound.is_playing();
            if ui
                .button(if playing { "Stop" } else { "Play it" })
                .clicked()
            {
                if playing {
                    self.sound.stop();
                } else {
                    self.preview_ringtone();
                }
            }
        });
        ui.weak("A WAV file. Leave it empty for the built-in tone: two tones at 440 and 480 Hz, two seconds on and four off.");

        // The two levels. They are not gains on a signal — they are how
        // loud the sounds are — so they are plain fractions.
        ui.horizontal(|ui| {
            let mut ringtone = self.config.audio.ringtone_volume;
            let ringtone_response = draw_level_knob(ui, "Ringtone", &mut ringtone);
            if ringtone_response.changed() {
                self.config.audio.ringtone_volume = ringtone;
            }
            let mut ringback = self.config.audio.ringback_volume;
            let ringback_response = draw_level_knob(ui, "Ringback", &mut ringback);
            if ringback_response.changed() {
                self.config.audio.ringback_volume = ringback;
            }
            // The file is written when the drag ends: writing it on
            // every step of a drag would write it sixty times a
            // second, on the thread that draws the window.
            if ringtone_response.drag_stopped() || ringback_response.drag_stopped() {
                self.save_settings();
            }
        });
        ui.add_space(10.0);

        ui.label(egui::RichText::new("SOUND CARD").strong().size(11.0));
        ui.separator();

        let inputs: Vec<String> = self
            .devices
            .iter()
            .filter(|device| device.is_input)
            .map(|device| device.name.clone())
            .collect();
        let outputs: Vec<String> = self
            .devices
            .iter()
            .filter(|device| device.is_output)
            .map(|device| device.name.clone())
            .collect();

        ui.horizontal(|ui| {
            ui.label("Microphone");
            let current = self.config.media.microphone.clone();
            egui::ComboBox::from_id_salt("microphone")
                .selected_text(device_label(&current))
                .width(260.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(current.is_empty(), "System default")
                        .clicked()
                    {
                        self.set_microphone(String::new());
                    }
                    for name in inputs.iter() {
                        if ui.selectable_label(current == *name, name).clicked() {
                            self.set_microphone(name.clone());
                        }
                    }
                });
        });

        ui.horizontal(|ui| {
            ui.label("Speaker");
            let current = self.config.media.speaker.clone();
            egui::ComboBox::from_id_salt("speaker")
                .selected_text(device_label(&current))
                .width(260.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(current.is_empty(), "System default")
                        .clicked()
                    {
                        self.set_speaker(String::new());
                    }
                    for name in outputs.iter() {
                        if ui.selectable_label(current == *name, name).clicked() {
                            self.set_speaker(name.clone());
                        }
                    }
                });
        });

        if self.devices.is_empty() && self.devices_loaded {
            ui.weak("This machine has no sound card that could be found.");
        }

        // A remote session is worth saying out loud: it is the one
        // case where the sound card is there and the microphone is not,
        // and the reason is a setting on the **client**.
        if self.remote_session {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("This is a remote session (RDP).")
                    .strong()
                    .color(egui::Color32::from_rgb(230, 162, 60)),
            );
            ui.weak(qsoftphone_media::REMOTE_SESSION_HINT);
            ui.weak(
                "The call still works: the peer hears silence, and this end still hears the peer.",
            );
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = match &self.sound_test {
                SoundTest::Playing => "Playing…",
                SoundTest::Failed(_) => "Test sound again",
                _ => "Test sound",
            };
            let playing = self.sound_test == SoundTest::Playing;
            if ui.add_enabled(!playing, egui::Button::new(label)).clicked() {
                self.play_test_sound();
            }
            if let SoundTest::Failed(why) = &self.sound_test {
                ui.weak(why.clone());
            }
        });
        ui.weak("A short tone through the speaker, to see that it works.");

        // The echo test: the microphone, through the speaker.
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = match &self.echo_test {
                EchoTest::Running => "Listening…",
                EchoTest::Done { .. } | EchoTest::Failed(_) => "Echo test again",
                _ => "Echo test",
            };
            let running = self.echo_test == EchoTest::Running;
            if ui.add_enabled(!running, egui::Button::new(label)).clicked() {
                self.play_echo_test();
            }
            match &self.echo_test {
                EchoTest::Failed(why) => {
                    ui.weak(why.clone());
                }
                EchoTest::Done { text, .. } => {
                    ui.weak(text.clone());
                }
                _ => {}
            }
        });
        ui.weak(
            "Your own voice, from the microphone, through the speaker. Wear headphones, \
             or the microphone hears the speaker and the test howls.",
        );
        ui.weak(
            "Speak during the test and watch the meter: if the bar does not move when \
             you talk, the microphone is not working.",
        );

        // The level meter, while the test runs.
        //
        // This is the answer to "the microphone does not work": if the
        // user speaks and the bar does not move, the microphone is not
        // working, and no amount of waiting will change that.
        if self.echo_test == EchoTest::Running {
            ui.add_space(4.0);
            draw_level_meter(ui, self.echo_level, self.echo_peak, 260.0, true);
            ui.weak(
                "Speak now. If the bar does not move, the microphone is muted or the \
                 wrong input is picked.",
            );
        }

        // The speaker the test used, and whether it is a headphone
        // jack — which is the commonest reason a test is silent.
        if let EchoTest::Done { speaker, .. } = &self.echo_test {
            if is_headphone(speaker) {
                ui.add_space(2.0);
                ui.weak(format!(
                    "The speaker is '{speaker}'. If nothing is plugged into it, there is no sound."
                ));
            }
        }

        ui.add_space(10.0);

        // The auto answer.
        //
        // One switch for the whole application: every account answers
        // by itself, or none of them does. The setting is drawn on a
        // copy and written back — the same rule as the status list
        // below: a widget owns the value it is drawn from, and the
        // copy is what the settings get.
        ui.label(egui::RichText::new("AUTO ANSWER").strong().size(11.0));
        ui.separator();

        let mut auto = self.config.auto_answer.clone();

        ui.checkbox(&mut auto.enabled, "Answer incoming calls by themselves");
        if auto.enabled {
            ui.horizontal(|ui| {
                ui.label("Answer after");
                ui.add(
                    egui::DragValue::new(&mut auto.delay_sec)
                        .range(0..=120)
                        .suffix(" seconds"),
                );
            });
            ui.weak("Zero seconds: the caller does not hear a ringtone at all.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Only when the INVITE carries the header");
                ui.add(
                    egui::TextEdit::singleline(&mut auto.header)
                        .id_salt("auto_answer_header")
                        .desired_width(170.0)
                        .hint_text("X-Auto-Answer"),
                );
            });
            ui.horizontal(|ui| {
                ui.label("with the value");
                ui.add(
                    egui::TextEdit::singleline(&mut auto.header_value)
                        .id_salt("auto_answer_header_value")
                        .desired_width(170.0)
                        .hint_text("agent-3"),
                );
            });

            // What the setting does, in words.
            //
            // A header with no value is a header that has to be
            // **there** — and a header with no name at all is the
            // unconditional case: every call is answered.
            let header = auto.header.trim();
            let value = auto.header_value.trim();
            if header.is_empty() {
                ui.weak("Every incoming call is answered, whatever it carries.");
            } else if value.is_empty() {
                ui.weak(format!(
                    "Only an INVITE that carries '{header}' is answered — with any value."
                ));
            } else {
                ui.weak(format!(
                    "Only an INVITE that carries '{header}: {value}' is answered."
                ));
            }
        } else {
            ui.weak("The calls ring until they are answered by hand.");
        }

        if auto != self.config.auto_answer {
            self.set_auto_answer(auto);
        }
        ui.add_space(10.0);

        // The video.
        //
        // The picture is a second stream beside the audio: a second
        // port, a second `m=` line in the offer, and a second codec
        // the peer may refuse. Everything about it is global, the way
        // the sound settings are: the camera is a device of the
        // machine, not of an account.
        //
        // It is at the bottom of the page so that the sound card's own
        // buttons stay where they were: a setting that is pushed out
        // of sight by the section above it is a setting that has gone
        // missing.
        ui.label(egui::RichText::new("VIDEO").strong().size(11.0));
        ui.separator();

        // The cameras are read on the runtime (§3), like the sound
        // card's devices.
        self.load_cameras();

        // The switch. Off is the ordinary case: a call is a voice call
        // until somebody turns the camera on, and a peer that has no
        // video never has to say no.
        let mut enabled = self.config.video.enabled;
        if ui.checkbox(&mut enabled, "Send the picture").changed() {
            self.set_video_enabled(enabled);
        }
        ui.weak("The offer carries a video line beside the audio one. A server that refuses the picture gets the call again without it.");
        ui.add_space(4.0);

        // The camera the picture comes from.
        let current = self.config.video.source.clone();
        ui.horizontal(|ui| {
            ui.label("Camera");
            egui::ComboBox::from_id_salt("video_source")
                .selected_text(device_label(&current))
                .width(260.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(current.is_empty(), "The first camera")
                        .clicked()
                    {
                        self.set_video_source(String::new());
                    }
                    // The names are taken out first: the loop borrows
                    // the list, and the click needs the app itself.
                    let names: Vec<String> = self
                        .cameras
                        .iter()
                        .map(|camera| camera.name.clone())
                        .collect();
                    for name in names.iter() {
                        if ui.selectable_label(current == *name, name).clicked() {
                            self.set_video_source(name.clone());
                        }
                    }
                });
        });
        if self.cameras.is_empty() && self.cameras_loaded {
            ui.weak("This machine has no camera that could be found.");
        }
        ui.add_space(4.0);

        // The video codecs, in the order the offer names them.
        let video_codecs = self.enabled_video_codecs();
        for codec in video_codecs.iter() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(codec.name()).strong());
                ui.weak("H.264 (RFC 6184).");
                if ui.small_button("▲").clicked() {
                    self.move_video_codec(*codec, true);
                }
                if ui.small_button("▼").clicked() {
                    self.move_video_codec(*codec, false);
                }
                if ui.small_button("×").clicked() {
                    self.remove_video_codec(*codec);
                }
            });
        }
        let other_codecs: Vec<qsoftphone_media::VideoCodec> = qsoftphone_media::VideoCodec::ALL
            .iter()
            .filter(|codec| !video_codecs.contains(codec))
            .copied()
            .collect();
        if !other_codecs.is_empty() {
            ui.horizontal(|ui| {
                ui.label("Add a codec:");
                let mut choice = other_codecs[0];
                egui::ComboBox::from_id_salt("add_video_codec")
                    .selected_text(choice.name())
                    .width(100.0)
                    .show_ui(ui, |ui| {
                        for codec in other_codecs.iter() {
                            if ui
                                .selectable_label(choice == *codec, codec.name())
                                .clicked()
                            {
                                choice = *codec;
                            }
                        }
                    });
                if ui.button("Add").clicked() {
                    self.add_video_codec(choice);
                }
            });
        }
        ui.add_space(10.0);

        self.draw_statuses(ui);
    }
}

/// The parts of the app the `--call` diagnostic drives.
///
/// The diagnostic is a call without a window: it registers, calls, and
/// says what the media did — which is the only way to find out what a
/// call carried when there is nobody at the machine to listen to it.
impl QSoftphoneApp {
    /// Start registering the selected account.
    pub fn start_registration(&mut self) {
        self.register_selected();
    }

    /// Whether the selected account is registered.
    pub fn is_registered(&self) -> bool {
        self.selected_account()
            .is_some_and(|account| self.registration_state(&account.id).is_registered())
    }

    /// Place a call to this number.
    pub fn call_now(&mut self, number: &str) {
        self.place_call_to(number);
    }

    /// Whether a call is up.
    pub fn call_is_up(&self) -> bool {
        self.calls().iter().any(|call| call.state == "connected")
    }

    /// The levels of the active call.
    ///
    /// The peer, what we send, and what the speaker was given: the
    /// three numbers that say where a silence is.
    pub fn levels_of_active(&self) -> Option<String> {
        let call = self.active_call()?;
        let status = self.calls.media_status(&call.account_id, &call.call_id)?;
        Some(format!(
            "peer={:.5} peer_peak={:.5} you={:.5} speaker={:.5}",
            status.incoming_level, status.incoming_peak, status.outgoing_peak, status.played_peak
        ))
    }

    /// What the media of the active call is doing.
    pub fn media_of_active(&self) -> Option<String> {
        let call = self.active_call()?;
        let status = self.calls.media_status(&call.account_id, &call.call_id)?;
        Some(format!(
            "codec={} pt={} port={} remote={:?} mic={:?} speaker={:?} problem={:?}",
            status.codec.name(),
            status.payload_type,
            status.port,
            status.remote,
            status.microphone,
            status.speaker,
            status.problem
        ))
    }

    /// What the video of the active call is doing.
    pub fn video_of_active(&self) -> Option<String> {
        let call = self.active_call()?;
        let status = self.calls.video_status(&call.account_id, &call.call_id)?;
        Some(format!(
            "codec={:?} pt={} port={} remote={:?} source={:?} sent={} received={} lost={} problem={:?}",
            status.codec.map(|codec| codec.name()),
            status.payload_type,
            status.port,
            status.remote,
            status.source,
            status.frames_sent,
            status.frames_received,
            status.frames_lost,
            status.problem
        ))
    }

    /// Hang the active call up.
    pub fn hangup_now(&mut self) {
        self.hangup_call();
    }
}

/// The level of a signal, in decibels against full scale.
///
/// Below the floor it is not a number at all, and saying "-inf dB"
/// would be a way of dressing up "nothing" as a measurement.
fn decibels(level: f32) -> Option<f32> {
    if level <= 1e-6 {
        None
    } else {
        Some(20.0 * level.log10())
    }
}

/// A level, as the user reads it.
fn level_text(level: f32) -> String {
    match decibels(level) {
        Some(db) => format!("{db:.0} dB"),
        None => "silent".to_string(),
    }
}

/// The call that goes on hold when another call is taken.
///
/// The other line: the call of the same account that is up, and is not
/// the one the user just took. A call that is over is not it, and a
/// call of another account is not it either.
fn the_other_call(calls: &[CallView], account_id: &str, keep: &str) -> Option<CallView> {
    calls
        .iter()
        .find(|call| {
            call.account_id == account_id
                && call.call_id != keep
                && !call.ended
                && call.state == "connected"
        })
        .cloned()
}

/// Whether the blink is on at this moment.
///
/// The blink is the notification for a call that is on hold: a little
/// over a second per cycle, which is slow enough not to be a flicker
/// and quick enough to be seen out of the corner of the eye.
///
/// The clock is egui's own, so the blink is the same on every frame
/// and does not depend on how fast the window is drawn.
fn blink_now(time: f64) -> bool {
    (time * 1.5).fract() < 0.5
}

/// What the transfer banner says (§5.6).
///
/// The wording is the C++'s (`CallController::onTransferStatus`), so
/// the two say the same thing about the same code:
///
/// ```text
/// 100            "Transferring… new target trying"
/// 180, 183       "Transferring… new target ringing"
/// 200            "Transferring… new target answered"
/// 400..=699      "Transfer failed: <code> (<reason>)"
/// any other      "Transfer ended (<reason>)", or "Transferring…"
/// ```
///
/// The last case is the one that matters: a code this build does not
/// know is still a transfer in flight, and saying "failed" about it
/// would be a lie.
///
/// One thing is **not** the C++'s: the *progress* decides whether the
/// transfer failed, not the code on its own, and the `noresource`
/// reason is dropped rather than shown.
///
/// The C++ reads `noresource` as "no route to the target" and says so
/// on every transfer that ends — including every **successful** one,
/// because RFC 3515 §2.4.7 asks for `terminated;reason=noresource` on
/// the final NOTIFY of a successful transfer. The C++'s own ordering
/// means the `100 Trying` in the body wins and the banner says the
/// transfer is still going; when the body has a `4xx` or `5xx` the
/// reason is shown, so the banner reads "Transfer failed: 486
/// (noresource)" — which says nothing useful.
///
/// So: the progress says whether it failed, the code says how far it
/// got, and `noresource` — which every terminating transfer carries —
/// is not shown at all.
fn transfer_status_text(progress: Option<TransferProgress>, code: i32, reason: &str) -> String {
    if progress == Some(TransferProgress::Failed) {
        // It failed. The code says how far it got.
        return match code {
            // It never got an answer: the transfer started and went
            // nowhere. That is the C++'s "no route to target".
            0 | 100..=199 => "Transfer failed: no route to target".to_string(),
            _ => transfer_failure_text(code, reason),
        };
    }

    match code {
        100 => "Transferring… new target trying".to_string(),
        180 | 183 => "Transferring… new target ringing".to_string(),
        200 => "Transferring… new target answered".to_string(),
        400..=699 => transfer_failure_text(code, reason),
        _ => {
            if !reason.is_empty() {
                format!("Transfer ended ({reason})")
            } else {
                "Transferring…".to_string()
            }
        }
    }
}

/// What a failed transfer says.
///
/// The reason is shown when it says something — but **not** when it is
/// `noresource`, which every terminating subscription carries and
/// which says nothing about the transfer at all.
fn transfer_failure_text(code: i32, reason: &str) -> String {
    if reason.is_empty() || reason.eq_ignore_ascii_case("noresource") {
        format!("Transfer failed: {code}")
    } else {
        format!("Transfer failed: {code} ({reason})")
    }
}

/// The colour of the transfer banner.
///
/// A failure is red and a finished transfer is green; anything in
/// between is the amber of something in progress.
fn transfer_status_colour(progress: Option<TransferProgress>) -> egui::Color32 {
    match progress {
        Some(TransferProgress::Failed) => egui::Color32::from_rgb(231, 76, 60),
        Some(TransferProgress::Answered) => egui::Color32::from_rgb(120, 200, 120),
        _ => egui::Color32::from_rgb(231, 176, 60),
    }
}

/// The number of lines the diagnosis is given.
///
/// Every diagnosis fits in two lines except the one about a path that
/// drops frames, and that one says the same thing more briefly now.
const DIAGNOSIS_LINES: f32 = 2.0;

/// The diagnosis, in a space of its own that never changes size.
///
/// The sentence appears and disappears as the levels move, and a line
/// that changes the height of the page moves every button under it.
/// The space is reserved and the text is clipped to it, so the
/// controls below never move; a sentence too long for its space says
/// the rest on hover.
fn draw_diagnosis(ui: &mut egui::Ui, text: &str) {
    let font = egui::FontId::proportional(12.0);
    let colour = egui::Color32::from_rgb(231, 176, 60);
    let width = ui.available_width();
    let line_height = ui.ctx().fonts_mut(|f| f.row_height(&font));

    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, line_height * DIAGNOSIS_LINES),
        egui::Sense::hover(),
    );

    if text.is_empty() {
        return;
    }

    let galley = ui.painter().layout(text.to_string(), font, colour, width);
    let clipped = galley.rect.height() > rect.height();
    ui.painter()
        .with_clip_rect(rect)
        .galley(rect.min, galley, colour);
    if clipped {
        response.on_hover_text(text.to_string());
    }
}

/// The level below which there is nothing to hear: -40 dB.
///
/// A voice is well above this. A line that carries less carries room
/// noise, and saying so is a true thing to say.
const TOO_QUIET: f32 = 0.01;

/// The quietest a volume knob goes: -40 dB.
///
/// A tenth of the level it started at. Below this the knob is off,
/// and a knob that goes further only makes the first step smaller.
const MIN_DB: f32 = -40.0;

/// The loudest the microphone goes: +24 dB.
///
/// That is a **preamp**: the microphone turned up until the voice is
/// louder than the room it is in. Further is not better — the room
/// comes up with the voice.
const MAX_MIC_DB: f32 = 24.0;

/// The loudest the speaker goes: +12 dB.
///
/// Louder than unity, because a headphone on a quiet machine is
/// quiet, and the sound card's own volume is not under this app's
/// control.
const MAX_SPEAKER_DB: f32 = 12.0;

/// A gain, in decibels.
///
/// A gain is a multiplier and a knob is in decibels: 0 dB is no
/// change at all, and the scale is the one every mixing desk and
/// every telephone uses.
fn gain_in_decibels(gain: f32) -> f32 {
    if gain <= 0.0 {
        return MIN_DB;
    }
    (20.0 * gain.log10()).max(MIN_DB)
}

/// A gain, from decibels.
fn gain_from_decibels(decibels: f32) -> f32 {
    10f32.powf(decibels / 20.0)
}

/// Draw a volume knob: a slider, and the level it is at.
///
/// The slider is the knob and the number beside it is where the knob
/// is: a gain on its own ("×1.8") means nothing to a user, and
/// decibels mean something to everybody.
fn draw_volume_knob(
    ui: &mut egui::Ui,
    label: &str,
    decibels: &mut f32,
    range: std::ops::RangeInclusive<f32>,
) -> egui::Response {
    ui.horizontal(|ui| {
        ui.label(label);
        let response = ui.add_sized(
            [110.0, 18.0],
            egui::Slider::new(decibels, range).show_value(false),
        );
        ui.label(
            egui::RichText::new(format!("{decibels:+.0} dB"))
                .small()
                .color(egui::Color32::GRAY),
        );
        response
    })
    .inner
}

/// Draw a slider for a level that is a plain fraction, from 0 to 1.
///
/// The call's volumes are in decibels, because they are gains on a
/// signal. The ringtone and the ringback are not gains on a signal:
/// they are how loud a sound is, and a fraction is what that is.
fn draw_level_knob(ui: &mut egui::Ui, label: &str, level: &mut f32) -> egui::Response {
    ui.horizontal(|ui| {
        ui.label(label);
        let response = ui.add_sized(
            [110.0, 18.0],
            egui::Slider::new(level, 0.0..=1.0).show_value(false),
        );
        ui.label(
            egui::RichText::new(format!("{:.0}%", *level * 100.0))
                .small()
                .color(egui::Color32::GRAY),
        );
        response
    })
    .inner
}

/// Where the silence is, in a call.
///
/// The three numbers — what the peer sent, what the microphone picked
/// up and what the speaker was given — say which of the three things
/// went wrong. Saying "there is no sound" and stopping there is what
/// makes a call like this take an afternoon.
///
/// The peer is judged on the level **now** and not on the peak: a
/// line that carried a beep in the first second and room noise ever
/// since is quiet, and the peak would say the opposite.
fn silence_diagnosis(status: &qsoftphone_media::MediaStatus) -> Option<String> {
    if status.mic_muted {
        return Some("The microphone is muted: the peer hears silence.".to_string());
    }
    if status.speaker_muted {
        return Some("The speaker is muted.".to_string());
    }
    // The path is losing the audio. This is said before the levels,
    // because it is the reason the levels are what they are: a peer
    // whose frames are being dropped is not a quiet peer.
    //
    // And with G.722 it is worse than a dropout. That codec is ADPCM
    // and it keeps a state, so one lost frame leaves the decoder at
    // the other end out of step, and everything after it is noise.
    // G.711 loses a frame and carries on.
    let lost = status.peer_lost;
    let total = lost + status.peer_received;
    if total > 0 && lost * 10 >= total {
        let percent = lost * 100 / total;
        let mut sentence = format!(
            "The path is dropping the audio: {lost} of the peer's {total} frames never arrived \
             ({percent}%)."
        );
        if status.codec == qsoftphone_media::Codec::G722 {
            sentence
                .push_str(" With G.722 every lost frame leaves the peer's decoder out of step.");
        }
        return Some(sentence);
    }
    if status.incoming_peak <= 1e-6 {
        return Some(
            "The peer is sending silence — there is nothing on the line to hear.".to_string(),
        );
    }
    if status.incoming_level < TOO_QUIET {
        return Some(
            "The peer is sending, but it is too quiet to hear — their microphone is muted, \
             too far away, or turned down."
                .to_string(),
        );
    }
    if status.played_peak <= 1e-6 {
        return Some(
            "The peer is sending audio, but the speaker is getting silence — the sound card is not playing it."
                .to_string(),
        );
    }
    if status.played_peak < TOO_QUIET {
        return Some(
            "The audio reached the speaker, but it is too quiet to hear — turn the speaker \
             volume up."
                .to_string(),
        );
    }
    if status.sent_peak <= 1e-6 {
        // Nothing is leaving this machine. Either the microphone heard
        // nothing at all, or what it heard is being turned down so far
        // that nothing gets through.
        return Some("The peer hears nothing: nothing is leaving this machine.".to_string());
    }
    if status.outgoing_peak < TOO_QUIET {
        return Some(
            "The microphone is picking up almost nothing — turn the microphone volume up, or the \
             peer will hear silence."
                .to_string(),
        );
    }
    None
}

/// The bar that shows how loud the microphone is.
///
/// The scale runs from **-60 dB to 0 dB**, because that is the range
/// a voice lives in: -60 dB is the floor of a quiet room, and 0 dB is
/// as loud as it can get without clipping.
///
/// `max_width` is how much of the row the bar may take: the settings
/// page gives it the whole width, and a call row has numbers to put
/// beside it.
///
/// `readout` says whether the number in decibels is painted next to
/// the bar. When it is, the number is given room in the layout: a
/// The picture on the call page.
///
/// The frame comes off the video stream as an I420 picture, is turned
/// into RGBA, and is put into a texture. The texture is kept between the
/// frames: a new one every frame would make the graphics card upload a
/// picture that has not changed.
///
/// The panel is a function of its own so that the picture can be proved
/// on its own — the frame that reaches the screen is the one the video
/// stream gave, and the texture that carries it is the same one from one
/// frame to the next.
fn draw_video_panel(
    ui: &mut egui::Ui,
    status: Option<&qsoftphone_media::VideoStatus>,
    frame: Option<&qsoftphone_media::VideoFrame>,
    texture: &mut Option<egui::TextureHandle>,
) {
    if let Some(status) = status {
        ui.label(
            egui::RichText::new(status.summary())
                .small()
                .color(egui::Color32::GRAY),
        );
    }
    let Some(frame) = frame else {
        return;
    };
    let rgba = frame.to_rgba();
    let size = [frame.width as usize, frame.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
    let handle = match texture {
        Some(handle) => {
            handle.set(image, egui::TextureOptions::LINEAR);
            handle.clone()
        }
        None => {
            let handle = ui
                .ctx()
                .load_texture("call-video", image, egui::TextureOptions::LINEAR);
            *texture = Some(handle.clone());
            handle
        }
    };
    // The picture keeps its own shape: a wide camera and a tall one are
    // both cameras.
    let ratio = frame.height as f32 / frame.width.max(1) as f32;
    let width = 320.0_f32.min(ui.available_width());
    ui.add(egui::Image::from_texture(&handle).fit_to_exact_size(egui::vec2(width, width * ratio)));
}

/// number painted outside the space the bar was given lands on top of
/// whatever comes next, and two pieces of text on top of each other
/// are two unreadable pieces of text.
fn draw_level_meter(ui: &mut egui::Ui, level: f32, peak: f32, max_width: f32, readout: bool) {
    let height = 14.0;
    let text = match decibels(level) {
        Some(db) => format!("{db:.0} dB"),
        None => "-inf dB".to_string(),
    };
    let font = egui::FontId::proportional(12.0);
    let colour = ui.visuals().text_color();

    // The number belongs to the meter, so it has to be given room in
    // the layout and not painted over whatever the meter does not
    // cover.
    let gap = 8.0;
    let text_width = if readout {
        ui.ctx()
            .fonts_mut(|f| f.layout_no_wrap(text.clone(), font.clone(), colour))
            .rect
            .width()
    } else {
        0.0
    };

    // The bar gets what is left of the row.
    let bar_width = (ui.available_width() - text_width - gap).clamp(24.0, max_width.max(24.0));
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(bar_width + text_width + gap, height),
        egui::Sense::hover(),
    );
    let bar = egui::Rect::from_min_size(rect.min, egui::vec2(bar_width, height));

    let to_fill = |value: f32| {
        let db = decibels(value).unwrap_or(-120.0);
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    };

    let track = if ui.visuals().dark_mode { 45 } else { 200 };
    ui.painter()
        .rect_filled(bar, 2.0, egui::Color32::from_gray(track));

    let fill = to_fill(level);
    if fill > 0.0 {
        let filled =
            egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fill, bar.height()));
        let colour = if decibels(level).unwrap_or(-120.0) > -6.0 {
            egui::Color32::from_rgb(231, 76, 60)
        } else {
            egui::Color32::from_rgb(61, 220, 151)
        };
        ui.painter().rect_filled(filled, 2.0, colour);
    }

    // The peak hold: where the loudest moment was.
    let hold = to_fill(peak);
    if hold > 0.0 {
        let x = bar.min.x + bar.width() * hold;
        ui.painter().line_segment(
            [egui::pos2(x, bar.min.y), egui::pos2(x, bar.max.y)],
            egui::Stroke::new(1.5, egui::Color32::from_gray(220)),
        );
    }

    if readout {
        ui.painter().text(
            rect.left_center() + egui::vec2(bar_width + gap, 0.0),
            egui::Align2::LEFT_CENTER,
            &text,
            font,
            colour,
        );
    }
}

/// Whether a device name is a headphone jack.
///
/// It is a guess from the name, and it is only used to say something
/// helpful: a headphone jack with nothing plugged into it is the
/// commonest reason a test is silent.
fn is_headphone(name: &str) -> bool {
    name.to_lowercase().contains("headphone")
}

/// What the echo test heard, in words.
///
/// The **device names** are in the text: a test that is quiet is usually
/// a test that ran on a device the user did not mean to use, and the
/// only way to know which device it was is to say so.
///
/// The **level** is in the text too, in decibels. A yes/no answer is
/// not enough: "the microphone was silent" and "the microphone heard a
/// whisper at -58 dB" are the same word and completely different
/// problems, and only the number tells them apart.
///
/// What the number cannot do is say *whose* voice it was: a quiet room
/// and a voice two metres away are at the same level. That is what the
/// **meter** is for — the user speaks, and watches it move.
fn echo_report_text(report: &qsoftphone_media::EchoReport) -> String {
    let devices = format!("{} into {}", report.microphone, report.speaker);
    if report.samples == 0 {
        return format!("The microphone sent nothing at all — it never ran ({devices}).");
    }
    let Some(db) = decibels(report.peak) else {
        return format!("The microphone was silent — nothing came in ({devices}).");
    };
    if db < -55.0 {
        return format!(
            "The microphone heard nothing: it stayed at {db:.0} dB ({devices}). \
             If you spoke, the microphone is muted or the wrong input is picked."
        );
    }
    format!("Something came in; the loudest moment was {db:.0} dB ({devices}).")
}

/// The widths of the history table's columns.
///
/// They are **fixed**, and that is the whole point of drawing the
/// table by hand instead of with a grid: the details of a row are
/// long — the full SIP URI, the exact timestamps — and a grid sizes
/// its columns by what is in them, so the details would widen the
/// table and then have nowhere to go but below the whole thing, where
/// a long history puts them out of sight. With fixed widths the
/// details go **under the row they belong to**.
const COL_DIR: f32 = 24.0;
const COL_NUMBER: f32 = 100.0;
const COL_ACCOUNT: f32 = 76.0;
const COL_DURATION: f32 = 68.0;
const COL_TIME: f32 = 60.0;
const COL_CODE: f32 = 44.0;
const COL_STATUS: f32 = 58.0;

/// What the row's buttons need: "Redial" and "Details" side by side.
///
/// Measured: the two buttons are 116 points wide together, and the
/// column has to hold them both.
const COL_ACTIONS: f32 = 124.0;

/// The gap between two columns of the history table.
const COL_GAP: f32 = 8.0;

/// The height of a row of the history table.
///
/// One line, or two when the call had a name under the number.
const ROW_HEIGHT: f32 = 18.0;
const ROW_TWO_LINES: f32 = 32.0;

/// One cell of the history table.
///
/// The cell is placed at a rect the caller computes, so the columns
/// line up and a long value cannot widen the table. egui's own grid
/// cannot do this: it sizes its columns by what is in them.
fn table_cell<R>(ui: &mut egui::Ui, rect: egui::Rect, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
        add,
    )
    .inner
}

/// The size of a keypad button.
///
/// The keypad is in the middle of the page now, so the buttons can be
/// the size a keypad's buttons are.
const KEYPAD_BUTTON: egui::Vec2 = egui::vec2(46.0, 32.0);

/// How long the echo test listens.
///
/// Long enough to say a word in, short enough not to be a nuisance.
const ECHO_SECONDS: f64 = 5.0;

/// How long the echo test may take before it is given up on.
///
/// The test opens the sound card, and a sound card can fail to answer:
/// a device that was unplugged, a driver that is wedged. The test runs
/// on its own thread, so the window stays alive — but the button must
/// not sit at "Listening…" for ever.
const ECHO_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The colour the history list shows a result in.
///
/// The colour is decided in the core crate, next to the label, so the
/// legend above the list and the rows below it cannot drift apart.
fn result_color(result: CallResult) -> egui::Color32 {
    let (r, g, b) = result.color();
    egui::Color32::from_rgb(r, g, b)
}

/// The colour the history list shows a direction's mark in.
///
/// Like the result colour, it is decided in the core crate — the mark
/// and its colour belong together, and the legend draws the same mark
/// in the same colour.
fn direction_color(direction: HistoryDirection) -> egui::Color32 {
    let (r, g, b) = direction.color();
    egui::Color32::from_rgb(r, g, b)
}

/// The mark that says which way a call was going.
///
/// It is **drawn**, not typed. The app's font has no arrows in it, and
/// a character the font does not have is a little empty box — which is
/// exactly what the history's direction column showed before this was
/// drawn by hand.
///
/// The character is still there, in the accessibility tree, so a screen
/// reader says "rightwards arrow" and not nothing at all; it is only
/// not painted.
fn direction_mark(ui: &mut egui::Ui, direction: HistoryDirection) {
    let text = egui::RichText::new(direction.arrow()).color(egui::Color32::TRANSPARENT);
    let rect = ui.add(egui::Label::new(text)).rect;
    let side = rect.height().min(11.0);
    let mark = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let color = direction_color(direction);
    let painter = ui.painter();

    match direction {
        HistoryDirection::Outgoing => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(mark.left() + 1.0, mark.top()),
                    egui::pos2(mark.right(), mark.center().y),
                    egui::pos2(mark.left() + 1.0, mark.bottom()),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        HistoryDirection::Incoming => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(mark.right() - 1.0, mark.top()),
                    egui::pos2(mark.left(), mark.center().y),
                    egui::pos2(mark.right() - 1.0, mark.bottom()),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        HistoryDirection::Missed => {
            // A cross, the way the C++ marks a missed call.
            let stroke = egui::Stroke::new(1.8, color);
            let inset = 2.0;
            painter.line_segment(
                [
                    egui::pos2(mark.left() + inset, mark.top() + inset),
                    egui::pos2(mark.right() - inset, mark.bottom() - inset),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(mark.right() - inset, mark.top() + inset),
                    egui::pos2(mark.left() + inset, mark.bottom() - inset),
                ],
                stroke,
            );
        }
    }
}

/// What the codec is, for the settings page.
fn codec_note(codec: Codec) -> &'static str {
    match codec {
        Codec::Pcmu => "G.711 µ-law, 8 kHz",
        Codec::Pcma => "G.711 A-law, 8 kHz",
        Codec::G722 => "G.722, 16 kHz wideband",
        Codec::Opus => "Opus, 16 kHz wideband, RFC 6716",
    }
}

/// What the device picker shows for a device name.
fn device_label(name: &str) -> String {
    if name.trim().is_empty() {
        "System default".to_string()
    } else {
        name.to_string()
    }
}

impl eframe::App for QSoftphoneApp {
    /// What the app does when it ticks, visible or not.
    ///
    /// eframe calls this for a window that is **hidden** — and a
    /// window that is hidden is an app that is in the tray, still
    /// registered, still answering the calls. Everything that has to
    /// happen while the app is out of sight happens here; see
    /// [`QSoftphoneApp::think`].
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.think(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    /// Do what the leave hooks say when the app closes.
    ///
    /// An account that is in a status when the window goes has left it:
    /// the capture that was started when the agent became ready is
    /// stopped here, and it is stopped **before** the process does.
    ///
    /// The glow context is not used: the capture is the user's own
    /// command, and the app does not know what it is.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.leave_everything();
    }
}

impl QSoftphoneApp {
    /// How often the window is drawn when nothing has asked for it.
    ///
    /// The events wake the window (§3), so this is only the safety
    /// net: it is how long the app may sit on the last picture if
    /// something changes without saying so.
    ///
    /// While something is **moving** the window is drawn fast: the
    /// level meter of the echo test, and the new-account form that is
    /// still settling into place.
    fn repaint_interval(&self) -> std::time::Duration {
        if self.echo_test == EchoTest::Running || self.add_form_scroll > 0 {
            LEVEL_POLL
        } else if self.calls().iter().any(|call| call.state == "onhold") {
            // A call that is on hold **blinks**, and a blink that does
            // not move is a row in the wrong colour for ever.
            HOLD_POLL
        } else {
            IDLE_POLL
        }
    }
}

/// How often the app looks at itself when nothing else is happening.
///
/// This is the **safety net**, not the way the app is kept up to date:
/// everything that changes says so and wakes the window. The net is
/// there for the things that do not say so — a lamp that changed, a
/// state another thread wrote — and a second is slow enough to cost
/// nothing and quick enough to be invisible.
const IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(1000);

/// How often the app looks at itself while the echo test is running.
///
/// The level meter has to move, and a tenth of a second is too slow for
/// a bar to look like a bar.
const LEVEL_POLL: std::time::Duration = std::time::Duration::from_millis(30);

/// How often the app looks at itself while a call is on hold.
///
/// The row of a held call blinks, and the blink is the notification:
/// the call is there, it is waiting, and the eye finds it. A tenth of
/// a second is quick enough for the blink to look like a blink and
/// slow enough not to cost anything.
const HOLD_POLL: std::time::Duration = std::time::Duration::from_millis(120);

/// When the process started.
///
/// The first frame says how long it took to get there.
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Say when the process started.
///
/// The first thing [`main`] does, so that the time to the first frame
/// includes everything: the database, the settings, the font and the
/// graphics device.
pub fn mark_started() {
    let _ = STARTED.set(std::time::Instant::now());
}

/// A number in a column of its own.
///
/// The numbers are the same width whatever they are, so they line up
/// down the panel — and a column of numbers is a column that can be
/// read down as well as across.
fn number(ui: &mut egui::Ui, value: usize) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 14.0), egui::Sense::hover());
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        format!("{value}"),
        egui::FontId::proportional(11.0),
        egui::Color32::GRAY,
    );
}

/// What the panel says about the messages that are waiting.
///
/// The panel is narrow, so the label is short: the count, and the word
/// that says what it is.
fn waiting_label(state: &WaitingMessages) -> String {
    match state.count_or_none() {
        Some(count) => format!("{count} waiting"),
        None => "waiting".to_string(),
    }
}

/// What the Messages page says about the messages that are waiting.
///
/// The page has room, so it says the whole of it — and a server that
/// says only **that** something is waiting is not asked for a number it
/// did not give.
fn waiting_sentence(state: &WaitingMessages) -> String {
    match state.count_or_none() {
        Some(1) => "The server says 1 message is waiting.".to_string(),
        Some(count) => format!("The server says {count} messages are waiting."),
        None => "The server says messages are waiting.".to_string(),
    }
}

/// The name of an account.
///
/// It is the label the user gave it, and when there is no label it is
/// the account's own user — which is the extension the account calls
/// from. The places that say whose something is — the lamp in the left
/// panel, the title of a group — use it.
fn account_name(account: &Account) -> String {
    let label = account.label.trim();
    if !label.is_empty() {
        return label.to_string();
    }
    let user = account.user.trim();
    if !user.is_empty() {
        return user.to_string();
    }
    account.id.clone()
}

/// The kinds of action an account can have, and what they are called.
///
/// The first one is "nothing": an account whose status is only a label
/// is the ordinary case, and it is the one that has to be easy to say.
const ACTION_KINDS: [(&str, &str); 5] = [
    ("", "Nothing"),
    ("dial", "Dial a code"),
    ("script", "Run a script"),
    ("http", "Run an HTTP query"),
    ("plugin", "Use a plugin"),
];

/// Draw one hook of a status: what it does, and where.
///
/// The two hooks of a status are the same widget with a different word
/// in front of them, and the word is what tells the user which one is
/// which.
fn draw_hook(ui: &mut egui::Ui, hook: &mut StatusHook, salt: &str, label: &str) {
    ui.horizontal(|ui| {
        ui.weak(label);
        egui::ComboBox::from_id_salt(("hook_kind", salt))
            .selected_text(action_kind_label(&hook.kind))
            .show_ui(ui, |ui| {
                for (kind, kind_label) in ACTION_KINDS {
                    ui.selectable_value(&mut hook.kind, kind.to_string(), kind_label);
                }
            });
        if !hook.kind.is_empty() {
            ui.add(
                egui::TextEdit::singleline(&mut hook.value)
                    .id_source(("hook_value", salt))
                    .desired_width(200.0)
                    .hint_text(action_value_hint(&hook.kind)),
            );
        }
        // The method and the body of an HTTP query.
        //
        // A GET is what a status that only *reports* needs, and a CRM
        // that is told to change something wants a PATCH: the method
        // is part of what the hook does, and the body is what it says.
        if hook.kind == "http" {
            let method = HttpMethod::from_name(&hook.method).unwrap_or_default();
            egui::ComboBox::from_id_salt(("hook_method", salt))
                .selected_text(method.name())
                .show_ui(ui, |ui| {
                    for method in HttpMethod::ALL {
                        ui.selectable_value(
                            &mut hook.method,
                            method.name().to_string(),
                            method.name(),
                        );
                    }
                });
            if method.carries_body() {
                ui.add(
                    egui::TextEdit::singleline(&mut hook.body)
                        .id_source(("hook_body", salt))
                        .desired_width(180.0)
                        .hint_text("{\"state\":\"online\"}"),
                );
            }
        }
    });
    // What the kind means, under the field: a field with no name is a
    // field the user does not know what to put in it.
    if !hook.kind.is_empty() {
        ui.weak(action_hint(&hook.kind));
    }
}

/// Draw one of the scripts of a status: the command, as a word.
///
/// The two scripts are the same widget with a different word in front
/// of them, and the word is what tells the user which one is which.
fn draw_script(ui: &mut egui::Ui, script: &mut String, salt: &str, label: &str) {
    ui.horizontal(|ui| {
        ui.weak(label);
        ui.add(
            egui::TextEdit::singleline(script)
                .id_source(("script", salt))
                .desired_width(320.0)
                .hint_text("powershell -File \"start-recording.ps1\""),
        );
    });
}

/// The name of a kind of action, for the combo box.
fn action_kind_label(kind: &str) -> &'static str {
    ACTION_KINDS
        .iter()
        .find(|(value, _)| *value == kind)
        .map(|(_, label)| *label)
        .unwrap_or("Nothing")
}

/// What a kind of action does, in a sentence.
///
/// The sentence is under the field, because a field with no name is a
/// field the user does not know what to put in it.
fn action_hint(kind: &str) -> &'static str {
    match kind {
        "dial" => {
            "The code is sent as DTMF if a call is up on the account, and called if there is none."
        }
        "script" => {
            "The command runs as it would be typed in a console — a screen capture, for example."
        }
        "http" => "The URL is fetched on a thread of its own, with the method and the body below.",
        "plugin" => "The plugin is stored and shown, and not run: the plugin host is out of scope.",
        _ => "Nothing happens when the status is set.",
    }
}

/// What the value of a kind of action is, in a word.
fn action_value_hint(kind: &str) -> &'static str {
    match kind {
        "dial" => "101",
        "script" => "capture.exe --screen",
        "http" => "https://crm.example.com/api/state",
        "plugin" => "bitrix",
        _ => "",
    }
}

/// What the trigger means, in a sentence.
///
/// The sentence is under the field, because a field with no name is a
/// field the user does not know what to put in it.
fn trigger_hint(trigger: EnterTrigger) -> &'static str {
    match trigger {
        EnterTrigger::Set => {
            "The capture starts every time the status is set — even the one the account is \
             already in."
        }
        EnterTrigger::Enter => {
            "The capture starts when the state becomes active, and when the app opens with \
             the account already in it."
        }
    }
}

/// The status of an account, as the button shows it.
///
/// The lamp is the same shape as the lamps in the left panel: a dot and
/// a word, in the colour of the state.
fn status_label(status: &StatusDefinition) -> egui::RichText {
    egui::RichText::new(format!("● {}", status.name))
        .color(status_colour(status))
        .strong()
}

/// The lamp alone, for the list in the left panel.
///
/// The list is narrow, and a word in it would push the account's own
/// name out of sight: the list says *that* the account is busy, and
/// the button says which busy it is.
fn status_lamp(status: &StatusDefinition) -> egui::RichText {
    egui::RichText::new("●")
        .color(status_colour(status))
        .strong()
}

/// The colour of a status.
///
/// It is the colour the user gave it, and the three that come with the
/// app are the colours of the lamps of the Busy Lamp Field: green for
/// free, amber for busy, grey for not there.
fn status_colour(status: &StatusDefinition) -> egui::Color32 {
    let (red, green, blue) = status.colour_rgb();
    egui::Color32::from_rgb(red, green, blue)
}

/// The colours a status can be given, in the settings.
///
/// They are the ones the lamps use, and a few more: a status is a
/// lamp, and a lamp that is only ever green or grey is a lamp that
/// says very little.
const STATUS_PALETTE: [(&str, (u8, u8, u8)); 8] = [
    ("#4cc06a", (0x4c, 0xc0, 0x6a)),
    ("#d8a630", (0xd8, 0xa6, 0x30)),
    ("#e74c3c", (0xe7, 0x4c, 0x3c)),
    ("#55aaff", (0x55, 0xaa, 0xff)),
    ("#9b59b6", (0x9b, 0x59, 0xb6)),
    ("#1abc9c", (0x1a, 0xbc, 0x9c)),
    ("#808080", (0x80, 0x80, 0x80)),
    ("#f5f5f5", (0xf5, 0xf5, 0xf5)),
];

/// The media settings, read out of the settings file.
///
/// The settings file keeps the codecs as names — it is a plain JSON
/// document the user may edit by hand — and the media plane wants
/// them as its own type.
fn media_config_of(config: &AppConfig) -> qsoftphone_media::MediaConfig {
    let codecs: Vec<Codec> = config
        .media
        .codecs
        .iter()
        .filter_map(|name| Codec::from_name(name))
        .collect();

    // An empty or unusable list is not a reason to have no codec: the
    // defaults speak all three.
    let codecs = if codecs.is_empty() {
        Codec::ALL.to_vec()
    } else {
        codecs
    };

    qsoftphone_media::MediaConfig {
        codecs,
        microphone: Some(config.media.microphone.clone()).filter(|n| !n.trim().is_empty()),
        speaker: Some(config.media.speaker.clone()).filter(|n| !n.trim().is_empty()),
        microphone_gain: config.audio.microphone_volume,
        speaker_gain: config.audio.speaker_volume,
    }
}

/// The video settings, read out of the settings file.
///
/// The same rule as the sound settings: the file keeps the codecs as
/// names, and the media plane wants them as its own type.
fn video_config_of(config: &AppConfig) -> qsoftphone_media::VideoConfig {
    let codecs: Vec<qsoftphone_media::VideoCodec> = config
        .video
        .codecs
        .iter()
        .filter_map(|name| qsoftphone_media::VideoCodec::from_name(name))
        .collect();

    // An empty or unusable list is not a reason to have no picture: the
    // default speaks the one codec there is.
    let codecs = if codecs.is_empty() {
        qsoftphone_media::VideoCodec::ALL.to_vec()
    } else {
        codecs
    };

    qsoftphone_media::VideoConfig {
        codecs,
        source: Some(config.video.source.clone()).filter(|n| !n.trim().is_empty()),
        bitrate: config.video.bitrate,
        framerate: config.video.framerate,
        width: config.video.width,
        height: config.video.height,
        enabled: config.video.enabled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callbar;
    use qsoftphone_core::model::call_event::CallEvent;
    use qsoftphone_core::model::message::MessageDirection;
    use qsoftphone_core::storage::Db;
    use qsoftphone_core::storage::history::HistoryStore;

    /// An app with one account, and the bus its call events arrive on.
    fn build_app(handle: tokio::runtime::Handle) -> (QSoftphoneApp, CallBus) {
        build_app_with(Db::open_in_memory().expect("db"), handle)
    }

    /// An app with **two** accounts, and the bus its call events arrive
    /// on.
    ///
    /// The second account is the one the account page used to have no
    /// room for. Both of them go into the store: saving one of them
    /// must not take the other one away.
    fn build_app_with_two_accounts(handle: tokio::runtime::Handle) -> (QSoftphoneApp, CallBus) {
        let (mut app, bus) = build_app(handle);
        let mut first = app.accounts[0].clone();
        // The domain is in the form and nowhere else, so a test can
        // tell one account's fields from the other's.
        first.domain = "office.example".to_string();
        let mut second = Account::new("Home", "sip.home.com:5060", "105", "pw", "udp");
        second.id = "acct-ui-2".to_string();
        second.domain = "home.example".to_string();
        let store = AccountStore::new(&app.db);
        store.upsert(&first).expect("the account is saved");
        store.upsert(&second).expect("the account is saved");
        app.reload();
        app.selected = app.accounts.iter().position(|a| a.id == "acct-ui-1");
        // The form is loaded from the store, so the test sees the
        // account as it is in it.
        reload_the_editor(&mut app);
        (app, bus)
    }

    /// An app with one account, over a given database.
    fn build_app_with(db: Db, handle: tokio::runtime::Handle) -> (QSoftphoneApp, CallBus) {
        let (app, bus, _) = build_app_with_sessions(db, handle);
        (app, bus)
    }

    /// An app with one account, and the sessions it watches.
    ///
    /// The Busy Lamp Field lives on a session — a subscription needs an
    /// endpoint to go out on — so a test that wants a lamp has to put a
    /// session in the registry.
    fn build_app_with_sessions(
        db: Db,
        handle: tokio::runtime::Handle,
    ) -> (QSoftphoneApp, CallBus, SessionRegistry) {
        let paths = AppPaths::under(std::env::temp_dir().join("qsoftphone-app-ui-test"));
        build_app_with_paths(paths, db, handle)
    }

    /// An app with one account, in a folder of its own.
    ///
    /// The settings file is in the folder, and a test that writes it
    /// must not write into the folder of another test: the tests run
    /// at the same time, and a test that reads a file another test is
    /// writing is a test that fails now and then.
    fn build_app_in_own_folder(
        name: &str,
        handle: tokio::runtime::Handle,
    ) -> (QSoftphoneApp, CallBus) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let paths = AppPaths::under(
            std::env::temp_dir().join(format!("qsoftphone-app-ui-test-{name}-{stamp}")),
        );
        let (app, bus, _) = build_app_with_paths(paths, Db::open_in_memory().expect("db"), handle);
        (app, bus)
    }

    /// An app with one account, in a given folder.
    fn build_app_with_paths(
        paths: AppPaths,
        db: Db,
        handle: tokio::runtime::Handle,
    ) -> (QSoftphoneApp, CallBus, SessionRegistry) {
        let sessions = SessionRegistry::new();
        let (bus, receiver) = CallBus::new();

        let mut app = QSoftphoneApp::new(
            paths,
            db,
            AppConfig::default(),
            handle,
            sessions.clone(),
            bus.clone(),
            receiver,
        );
        // The tests get a tray that is not there: there is no
        // notification area to put an icon in, and the tests are about
        // the window.
        app.set_tray(Some(Tray::absent()));

        // The tests do not beep. The player still knows what it would
        // be playing, so the decision is still tested — a test suite
        // that rings through every run is a suite people stop running.
        app.sound = qsoftphone_media::SoundPlayer::silent();

        // The store is empty, so the account is put in directly. The
        // id is what the call events are keyed by.
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.id = "acct-ui-1".to_string();
        app.accounts.push(account);
        app.selected = Some(0);
        app.load_selected();

        (app, bus, sessions)
    }

    /// The account with this id.
    ///
    /// The store lists the accounts by label, so a test that wants a
    /// particular one has to ask for it by id.
    fn account_by_id(app: &QSoftphoneApp, id: &str) -> Account {
        app.accounts
            .iter()
            .find(|account| account.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("there is no account {id}"))
    }

    /// The account with this id, to change.
    fn account_by_id_mut<'a>(app: &'a mut QSoftphoneApp, id: &str) -> &'a mut Account {
        app.accounts
            .iter_mut()
            .find(|account| account.id == id)
            .unwrap_or_else(|| panic!("there is no account {id}"))
    }

    /// The line that follows this one.
    ///
    /// The lamps are a list, and a number only means something next to
    /// the thing it numbers.
    fn line_after(text: &str, line: &str) -> Option<String> {
        let lines: Vec<&str> = text.lines().collect();
        let index = lines.iter().position(|found| *found == line)?;
        lines.get(index + 1).map(|found| (*found).to_string())
    }

    /// The line that comes before this one.
    fn line_before(text: &str, line: &str) -> Option<String> {
        let lines: Vec<&str> = text.lines().collect();
        let index = lines.iter().position(|found| *found == line)?;
        index
            .checked_sub(1)
            .and_then(|before| lines.get(before))
            .map(|found| (*found).to_string())
    }

    /// An incoming call, as the SIP layer would report it.
    ///
    /// The event carries the peer's **URI** — that is the C++'s
    /// `CallEvent` shape, and the history row needs the full URI.
    fn incoming_event() -> CallEvent {
        let mut event = CallEvent::new(CallEventType::IncomingCall);
        event.call_id = "call-1".to_string();
        event.call_direction = Some(Direction::Incoming);
        event.call_state = "ringing".to_string();
        event.caller = "sip:6666@sip.example.com".to_string();
        event.caller_id = "Alice".to_string();
        event.dialed_number = "6666".to_string();
        event
    }

    /// Run one frame of the UI, headlessly.
    ///
    /// The window is given a size: without one, egui lays the
    /// central panel out with no height at all, and everything below
    /// the first row is culled.
    fn frame(app: &mut QSoftphoneApp, ctx: &egui::Context) -> egui::FullOutput {
        frame_with(app, ctx, egui::RawInput::default())
    }

    /// The viewport commands the app sent in this frame.
    ///
    /// The window is the app's own: showing it, hiding it and
    /// cancelling a close are all commands to the window, and a command
    /// is the only thing a test can see.
    fn viewport_commands(output: &egui::FullOutput) -> Vec<egui::ViewportCommand> {
        output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|viewport| viewport.commands.clone())
            .unwrap_or_default()
    }

    /// Whether the app asked the window to be visible (or not).
    fn asked_for_visibility(output: &egui::FullOutput, visible: bool) -> bool {
        viewport_commands(output).into_iter().any(|command| {
            matches!(command, egui::ViewportCommand::Visible(wanted) if wanted == visible)
        })
    }

    /// Whether the app cancelled the close.
    fn cancelled_the_close(output: &egui::FullOutput) -> bool {
        viewport_commands(output)
            .into_iter()
            .any(|command| matches!(command, egui::ViewportCommand::CancelClose))
    }

    /// Run one frame of the UI with a given input.
    fn frame_with(
        app: &mut QSoftphoneApp,
        ctx: &egui::Context,
        mut input: egui::RawInput,
    ) -> egui::FullOutput {
        // The window is the size the app opens at: without a screen
        // rect, egui lays the central panel out with no height at
        // all, and everything below the first row is culled.
        //
        // A caller that gives a screen rect of its own keeps it: a
        // settings page that is taller than the window scrolls, and a
        // test that wants to see the bottom of the page needs a
        // window that is tall enough to hold it.
        if input.screen_rect.is_none() {
            input.screen_rect = Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1100.0, 700.0),
            ));
        }
        // The call bar is a window of its own, and eframe on the
        // desktop gives it one: the viewports are **not** embedded.
        // A test that embedded it would draw the bar inside the app's
        // own window, which is not what the app does.
        ctx.set_embed_viewports(false);
        let mut output = ctx.run_ui(input, |ui| {
            // eframe runs the logic before the UI, in the same pass —
            // and only the logic when the window is hidden. A test
            // that drives the app has to do the same, or it would not
            // be testing the app that runs.
            app.think(ui.ctx());
            app.draw(ui);
        });
        output.textures_delta.clear();
        output
    }

    /// Where a button with this label is on the page.
    ///
    /// The accessibility tree is what a screen reader gets, so it is
    /// also the one place that says where a button is.
    fn button_at(output: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
        let update = output.platform_output.accesskit_update.as_ref()?;
        update.nodes.iter().find_map(|(_, node)| {
            if node.label()? != label {
                return None;
            }
            let bounds = node.bounds()?;
            Some(egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            ))
        })
    }

    /// Where a piece of text is on the page.
    ///
    /// A plain label is a **value** in the accessibility tree and a
    /// button is a **name**, so both are looked for.
    fn text_at(output: &egui::FullOutput, text: &str) -> Option<egui::Rect> {
        let update = output.platform_output.accesskit_update.as_ref()?;
        update.nodes.iter().find_map(|(_, node)| {
            if node.value() != Some(text) && node.label() != Some(text) {
                return None;
            }
            let bounds = node.bounds()?;
            Some(egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            ))
        })
    }

    /// Every rectangle a piece of text is on.
    ///
    /// A word can be in two places at once — the name of an account is
    /// in the accounts list and in the history row — and a test that
    /// wants the one in the history has to be able to tell them apart.
    fn texts_at(output: &egui::FullOutput, text: &str) -> Vec<egui::Rect> {
        let Some(update) = output.platform_output.accesskit_update.as_ref() else {
            return Vec::new();
        };
        update
            .nodes
            .iter()
            .filter_map(|(_, node)| {
                let found = node.value() == Some(text) || node.label() == Some(text);
                if !found {
                    return None;
                }
                let bounds = node.bounds()?;
                Some(egui::Rect::from_min_max(
                    egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                    egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                ))
            })
            .collect()
    }

    /// Where a piece of text that **begins with** this is on the page.
    ///
    /// The history's details carry a timestamp, so the whole line is
    /// not known before the clock has been asked; the beginning of it
    /// is enough to find the line.
    fn text_starting_at(output: &egui::FullOutput, prefix: &str) -> Option<egui::Rect> {
        let update = output.platform_output.accesskit_update.as_ref()?;
        update.nodes.iter().find_map(|(_, node)| {
            let found = node.value().is_some_and(|v| v.starts_with(prefix))
                || node.label().is_some_and(|l| l.starts_with(prefix));
            if !found {
                return None;
            }
            let bounds = node.bounds()?;
            Some(egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            ))
        })
    }

    /// Where a piece of text is painted, as a rectangle.
    ///
    /// The shapes carry the text that was laid out, so this is where
    /// the text ended up — even when it is below the fold of a scroll
    /// area, which is the point: a test needs to know that the text
    /// moved when the page was scrolled.
    fn text_rect(output: &egui::FullOutput, text: &str) -> Option<egui::Rect> {
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                if text_shape.galley.job.text == text {
                    return Some(egui::Rect::from_min_size(
                        text_shape.pos,
                        text_shape.galley.size(),
                    ));
                }
            }
        }
        None
    }

    /// Click a button, by where it is.
    fn click_at(app: &mut QSoftphoneApp, ctx: &egui::Context, at: egui::Rect) {
        let pos = at.center();
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::PointerMoved(pos));
        input.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        input.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        frame_with(app, ctx, input);
    }

    /// Load the selected account's form again.
    ///
    /// The draft of an account is loaded **once** — a form left
    /// half-typed is still there when the user comes back to it — so a
    /// test that changes the stored account has to say that the editor
    /// is to be loaded again.
    fn reload_the_editor(app: &mut QSoftphoneApp) {
        if let Some(account) = app.selected_account().cloned() {
            app.edit_accounts
                .insert(account.id.clone(), Draft::from_account(&account));
        }
        app.load_selected();
    }

    /// Run the frames an opening animation needs.
    ///
    /// egui animates a block that opens, and the widgets in it are only
    /// laid out once the animation is over.
    fn settle(app: &mut QSoftphoneApp, ctx: &egui::Context) {
        for _ in 0..40 {
            frame(app, ctx);
        }
    }

    /// Open a folded block on the account page.
    ///
    /// The blocks of an account — its ringtone, its extra headers, the
    /// extensions it watches — are folded away until they are asked
    /// for. The fold is an animation, so it takes a few frames.
    fn open_block(app: &mut QSoftphoneApp, ctx: &egui::Context, title: &str) {
        ctx.enable_accesskit();
        // The account's own group opens first — it is the block the
        // other ones are in.
        settle(app, ctx);
        let output = frame(app, ctx);
        let header = button_at(&output, title)
            .unwrap_or_else(|| panic!("the page has no {title} block:\n{}", screen_text(&output)));
        click_at(app, ctx, header);
        settle(app, ctx);
    }

    /// The account's status, and the button that changes it.
    ///
    /// The button is in the account's **title**, so it is there whether
    /// the group is open or not: a status that is only visible when the
    /// group is open is a status nobody can see.
    #[tokio::test]
    async fn the_account_page_carries_the_status_button() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Account;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("Ready"),
            "the account's status is not on the page:\n{text}"
        );
        assert!(
            text.contains("STATUS"),
            "the status settings are not on the page:\n{text}"
        );
    }

    /// Give a status an **action**, and say which status it is.
    ///
    /// The action belongs to the **status** now: "Online dials 101" is
    /// one line in the settings, and it holds for every account that
    /// is online. An action on the account would be the same line
    /// written down once for every account the user has.
    fn status_with_hook(app: &mut QSoftphoneApp, id: &str, action: StatusAction) -> String {
        let definition = app
            .config
            .statuses
            .iter_mut()
            .find(|status| status.id == id)
            .expect("the status is one of the built-ins");
        definition.action = StatusHook::of(&action);
        id.to_string()
    }

    /// Give a status the **scripts** of the capture: the one that
    /// starts it and the one that stops it.
    ///
    /// The other half of the pair: "Ready starts the capture" and
    /// "Ready stops the capture" are two scripts of the same status.
    fn status_with_scripts(app: &mut QSoftphoneApp, id: &str, start: &str, stop: &str) -> String {
        let definition = app
            .config
            .statuses
            .iter_mut()
            .find(|status| status.id == id)
            .expect("the status is one of the built-ins");
        definition.start_script = start.to_string();
        definition.stop_script = stop.to_string();
        id.to_string()
    }

    /// Say when the capture of a status starts.
    fn status_trigger(app: &mut QSoftphoneApp, id: &str, trigger: EnterTrigger) {
        let definition = app
            .config
            .statuses
            .iter_mut()
            .find(|status| status.id == id)
            .expect("the status is one of the built-ins");
        definition.script_trigger = trigger;
    }

    /// A command that leaves a mark in a file.
    ///
    /// The scripts run on threads of their own, so the test cannot
    /// see them go: it counts the marks they leave instead.
    fn mark_command(marks: &std::path::Path) -> String {
        if cfg!(target_os = "windows") {
            format!("echo hit>>\"{}\"", marks.display())
        } else {
            format!("echo hit >> '{}'", marks.display())
        }
    }

    /// How many marks are in the file.
    fn marks_in(marks: &std::path::Path) -> usize {
        std::fs::read_to_string(marks)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    /// Wait for the marks to arrive, and say how many there are.
    ///
    /// The wait has an end: a test that waits for a mark that must
    /// **not** come does not wait for ever.
    fn wait_for_marks(marks: &std::path::Path, wanted: usize, millis: u64) -> usize {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(millis);
        let mut hits = 0;
        while std::time::Instant::now() < deadline {
            hits = marks_in(marks);
            if hits >= wanted {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        hits
    }

    /// The file the marks of a test are left in.
    fn marks_file(app: &QSoftphoneApp, name: &str) -> std::path::PathBuf {
        let folder = app.paths.data_dir().to_path_buf();
        std::fs::create_dir_all(&folder).expect("the folder is there");
        folder.join(name)
    }

    /// The accounts list is where the status is picked.
    ///
    /// The list says where every account is at a glance, and the lamp
    /// in it is the switch: the account the user is looking at is the
    /// account they change.
    #[tokio::test]
    async fn the_accounts_list_carries_the_status_button() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let output = frame(&mut app, &ctx);
        assert!(
            button_at(&output, "●").is_some(),
            "the accounts list has no status button:\n{}",
            screen_text(&output)
        );
    }

    /// The list of the user's statuses is what the button offers.
    #[tokio::test]
    async fn the_status_button_offers_the_users_statuses() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "●").expect("the accounts list has no status button");

        click_at(&mut app, &ctx, lamp);
        // The menu is a window of its own, and it is drawn on the
        // frame after the one that opened it.
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        for name in ["Ready", "Online", "Pause"] {
            assert!(
                text.contains(name),
                "the status button does not offer {name}:\n{text}"
            );
        }
    }

    /// The settings page is where the statuses are made.
    #[tokio::test]
    async fn the_settings_page_has_the_statuses() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        let output = frame(&mut app, &ctx);

        assert!(
            text_at(&output, "STATUSES").is_some(),
            "the settings page has no statuses section:\n{}",
            screen_text(&output)
        );
        assert!(
            button_at(&output, "+ Add a status").is_some(),
            "the settings page has no way to add a status:\n{}",
            screen_text(&output)
        );
    }

    /// A status of the user's own can be added, and it is in the list
    /// from then on.
    #[tokio::test]
    async fn a_status_of_the_users_own_can_be_added() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        assert_eq!(app.config.statuses.len(), 3);

        app.add_status();

        assert_eq!(app.config.statuses.len(), 4);
        let added = app.config.statuses.last().expect("the status is there");
        assert!(!added.is_built_in());
        assert_eq!(added.name, "");
    }

    /// The statuses that come with the app cannot be taken away: they
    /// are what an account falls back to.
    #[tokio::test]
    async fn a_built_in_status_cannot_be_taken_away() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.remove_status(0);
        assert_eq!(
            app.config.statuses.len(),
            3,
            "a built-in status was taken away"
        );
        assert!(app.config.status("ready").is_some());
    }

    /// A status of the user's own can be taken away.
    #[tokio::test]
    async fn a_status_of_the_users_own_can_be_taken_away() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.add_status();
        assert_eq!(app.config.statuses.len(), 4);

        app.remove_status(3);
        assert_eq!(app.config.statuses.len(), 3);
    }

    /// The hook is written to the settings file, and read back from it.
    #[tokio::test]
    async fn the_hook_is_saved_with_the_status() {
        let (mut app, _bus) = build_app_in_own_folder("hook", tokio::runtime::Handle::current());

        // "Online dials 101" — and the method of the HTTP hook is the
        // one the user chose.
        status_with_hook(&mut app, "online", StatusAction::Dial("101".to_string()));
        app.save_settings();

        let path = app.paths.config_file();
        let loaded = AppConfig::load(&path).expect("the settings file reads back");
        let online = loaded.status("online").expect("the status is there");
        assert_eq!(online.action.kind, "dial");
        assert_eq!(online.action.value, "101");
    }

    /// An HTTP hook keeps its method and its body.
    #[tokio::test]
    async fn an_http_hook_keeps_its_method_and_its_body() {
        let (mut app, _bus) = build_app_in_own_folder("http", tokio::runtime::Handle::current());

        status_with_hook(
            &mut app,
            "online",
            StatusAction::Http {
                method: HttpMethod::Patch,
                url: "https://crm.example.com/api/state".to_string(),
                body: "{\"state\":\"online\"}".to_string(),
            },
        );
        app.save_settings();

        let path = app.paths.config_file();
        let loaded = AppConfig::load(&path).expect("the settings file reads back");
        let online = loaded.status("online").expect("the status is there");
        assert_eq!(online.action.kind, "http");
        assert_eq!(online.action.method, "PATCH");
        assert_eq!(online.action.value, "https://crm.example.com/api/state");
        assert_eq!(online.action.body, "{\"state\":\"online\"}");
    }

    /// The hook of an account of an older build is not lost: it moves
    /// onto the status the account was in.
    ///
    /// "Online dials 101" was one line on one account; it is one line
    /// on the status now, and it holds for every account.
    #[tokio::test]
    async fn the_old_per_account_hook_moves_onto_the_status() {
        let db = Db::open_in_memory().expect("db");
        let store = AccountStore::new(&db);
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.id = "acct-ui-1".to_string();
        account.status = "pause".to_string();
        store.upsert(&account).expect("the account is saved");
        // The hook of an older build, in the column it was kept in.
        store
            .write_legacy_hook("acct-ui-1", r#"{"dial":"101"}"#)
            .expect("the old hook is written");

        let paths = AppPaths::under(std::env::temp_dir().join("qsoftphone-app-ui-test-migrate"));
        let sessions = SessionRegistry::new();
        let (bus, receiver) = CallBus::new();
        let app = QSoftphoneApp::new(
            paths,
            db,
            AppConfig::default(),
            tokio::runtime::Handle::current(),
            sessions,
            bus,
            receiver,
        );

        // The hook is on the status now.
        let pause = app.config.status("pause").expect("the status is there");
        assert_eq!(pause.action.kind, "dial");
        assert_eq!(pause.action.value, "101");

        // And the account has let it go.
        assert!(
            AccountStore::new(&app.db)
                .legacy_hooks()
                .expect("the old hooks are read")
                .is_empty(),
            "the old hook is still on the account"
        );
    }

    /// A status that has a hook of its own keeps it: the user wrote
    /// that one last, and it is the one they meant.
    #[tokio::test]
    async fn a_status_with_a_hook_of_its_own_keeps_it() {
        let db = Db::open_in_memory().expect("db");
        let store = AccountStore::new(&db);
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.id = "acct-ui-1".to_string();
        account.status = "pause".to_string();
        store.upsert(&account).expect("the account is saved");
        store
            .write_legacy_hook("acct-ui-1", r#"{"dial":"101"}"#)
            .expect("the old hook is written");

        // The status has a hook of its own: "Pause dials 555".
        let mut config = AppConfig::default();
        let pause = config
            .statuses
            .iter_mut()
            .find(|status| status.id == "pause")
            .expect("the status is there");
        pause.action = StatusHook::of(&StatusAction::Dial("555".to_string()));

        let paths = AppPaths::under(std::env::temp_dir().join("qsoftphone-app-ui-test-migrate-2"));
        let sessions = SessionRegistry::new();
        let (bus, receiver) = CallBus::new();
        let app = QSoftphoneApp::new(
            paths,
            db,
            config,
            tokio::runtime::Handle::current(),
            sessions,
            bus,
            receiver,
        );

        let pause = app.config.status("pause").expect("the status is there");
        assert_eq!(
            pause.action.value, "555",
            "the hook of the status was overwritten"
        );
    }

    /// The status is the account's own, and it is stored with the account.
    #[tokio::test]
    async fn setting_the_status_saves_it() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        app.set_account_status(&account_id, "pause");

        // It is in the store.
        let stored = AccountStore::new(&app.db)
            .get(&account_id)
            .expect("the account is read")
            .expect("the account is there");
        assert_eq!(stored.status, "pause");

        // And in the app's own list, so the lamp in the left panel says
        // it without the page being opened.
        assert_eq!(app.accounts[0].status, "pause");
    }

    /// A status of the user's own is a status like any other.
    #[tokio::test]
    async fn a_status_of_the_users_own_can_be_set() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        app.config.statuses.push(StatusDefinition {
            id: "in a meeting".to_string(),
            name: "In a meeting".to_string(),
            colour: "#9b59b6".to_string(),
            ..Default::default()
        });

        app.set_account_status(&account_id, "in a meeting");

        let stored = AccountStore::new(&app.db)
            .get(&account_id)
            .expect("the account is read")
            .expect("the account is there");
        assert_eq!(stored.status, "in a meeting");
        assert!(
            app.status.contains("In a meeting"),
            "the status line does not say the status: {}",
            app.status
        );
    }

    /// A status that is not in the list is not a status: the account
    /// goes back to the default one.
    #[tokio::test]
    async fn a_status_that_is_not_there_falls_back_to_the_default() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        app.set_account_status(&account_id, "lunch");

        let stored = AccountStore::new(&app.db)
            .get(&account_id)
            .expect("the account is read")
            .expect("the account is there");
        assert_eq!(stored.status, "ready");
    }

    /// The button says what the account's status is.
    #[tokio::test]
    async fn the_button_says_the_status() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Account;
        app.set_account_status(&account_id, "online");

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Online"),
            "the button does not say the account's status:\n{text}"
        );
    }

    /// The hook is the status's, and it runs when the status is set.
    #[tokio::test]
    async fn the_hook_belongs_to_the_status() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        // "Pause dials 555" — one line, and it holds for every
        // account that is paused.
        status_with_hook(&mut app, "pause", StatusAction::Dial("555".to_string()));

        app.set_account_status(&account_id, "pause");

        // There is no call up, so the code is called: the dialer holds
        // what was dialled.
        assert_eq!(app.dial_number, "555");
    }

    /// A call that is up on the account takes the code as DTMF; a call
    /// that is not there is dialled.
    #[tokio::test]
    async fn the_code_is_dialled_when_there_is_no_call() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        status_with_hook(&mut app, "ready", StatusAction::Dial("*51".to_string()));

        app.set_account_status(&account_id, "ready");

        assert_eq!(app.dial_number, "*51");
    }

    /// A script runs on a thread of its own, and what it says comes
    /// back on the channel.
    #[tokio::test]
    async fn a_script_action_runs_and_says_what_it_did() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        status_with_hook(
            &mut app,
            "online",
            StatusAction::Script(if cfg!(target_os = "windows") {
                "cmd /C exit 0".to_string()
            } else {
                "true".to_string()
            }),
        );

        app.set_account_status(&account_id, "online");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            app.drain_actions();
            if app.status.contains("the command ran") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            app.status.contains("the command ran"),
            "the script did not report back: {}",
            app.status
        );
    }

    /// The plugin is stored and shown, and not run: §8 of the brief
    /// puts the plugin host out of scope.
    #[tokio::test]
    async fn the_plugin_action_says_it_is_not_there_yet() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        status_with_hook(
            &mut app,
            "online",
            StatusAction::Plugin("bitrix".to_string()),
        );

        app.set_account_status(&account_id, "online");

        assert!(
            app.status.contains("not there yet"),
            "the plugin was not reported as missing: {}",
            app.status
        );
    }

    /// The action and the capture run **together**.
    ///
    /// This is what the user asked for: the softphone tells the PBX
    /// that the agent is ready, and the capture starts, in the same
    /// breath.
    #[tokio::test]
    async fn the_action_and_the_capture_run_together() {
        let (mut app, _bus) =
            build_app_in_own_folder("together", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        // "Ready dials 101" — the softphone tells the PBX.
        status_with_hook(&mut app, "ready", StatusAction::Dial("101".to_string()));
        // And the capture starts at the same time.
        let marks = marks_file(&app, "start.txt");
        status_with_scripts(&mut app, "ready", &mark_command(&marks), "");

        app.set_account_status(&account_id, "ready");

        assert_eq!(
            app.dial_number, "101",
            "the action of the status did not run"
        );
        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not start at the same time"
        );
    }

    /// The stop script runs when the account leaves the status.
    ///
    /// This is what stops the capture: the capture was started when
    /// the agent became ready, and it is stopped when they stop being
    /// ready.
    #[tokio::test]
    async fn the_stop_script_runs_when_the_status_changes() {
        let (mut app, _bus) = build_app_in_own_folder("stop", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        let marks = marks_file(&app, "stop.txt");
        status_with_scripts(&mut app, "ready", "", &mark_command(&marks));

        // The account is in Ready and it is put into Pause: Ready is
        // left, and the capture stops.
        app.set_account_status(&account_id, "pause");

        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not stop when the status changed"
        );
    }

    /// An account that stays in its status has not left it.
    #[tokio::test]
    async fn the_stop_script_does_not_run_without_a_change() {
        let (mut app, _bus) =
            build_app_in_own_folder("stop-same", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        let marks = marks_file(&app, "stop.txt");
        status_with_scripts(&mut app, "ready", "", &mark_command(&marks));

        // The account is already in Ready.
        app.set_account_status(&account_id, "ready");

        assert_eq!(
            wait_for_marks(&marks, 1, 500),
            0,
            "the capture stopped although the status did not change"
        );
    }

    /// The capture starts only when the state becomes active — and not
    /// when the status is set again.
    #[tokio::test]
    async fn the_capture_starts_only_when_the_status_becomes_active() {
        let (mut app, _bus) =
            build_app_in_own_folder("trigger-enter", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        let marks = marks_file(&app, "start.txt");
        status_with_scripts(&mut app, "ready", &mark_command(&marks), "");
        status_trigger(&mut app, "ready", EnterTrigger::Enter);

        // The account is already in Ready: setting it again is not a
        // change, and the capture does not start again.
        app.set_account_status(&account_id, "ready");
        assert_eq!(
            wait_for_marks(&marks, 1, 500),
            0,
            "the capture started without a change"
        );

        // It goes away and comes back: now it is a change.
        app.set_account_status(&account_id, "pause");
        app.set_account_status(&account_id, "ready");
        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not start on the change"
        );
    }

    /// The capture starts every time the status is set — even the
    /// status the account is already in.
    #[tokio::test]
    async fn the_capture_starts_every_time_the_status_is_set() {
        let (mut app, _bus) =
            build_app_in_own_folder("trigger-set", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        let marks = marks_file(&app, "start.txt");
        status_with_scripts(&mut app, "ready", &mark_command(&marks), "");
        status_trigger(&mut app, "ready", EnterTrigger::Set);

        app.set_account_status(&account_id, "ready");
        // The two commands are not run at the same time: two writers
        // of one file at once is a race of the test, not of the app.
        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not start"
        );

        app.set_account_status(&account_id, "ready");
        assert_eq!(
            wait_for_marks(&marks, 2, 10_000),
            2,
            "the capture did not start every time the status was set"
        );
    }

    /// The app opens with the account already in a status whose
    /// trigger is **only when it becomes active**: the capture starts
    /// by itself, and the agent does not have to press anything.
    ///
    /// This is what makes the capture of a ready agent start with the
    /// app.
    #[tokio::test]
    async fn the_capture_starts_when_the_app_starts() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let paths = AppPaths::under(
            std::env::temp_dir().join(format!("qsoftphone-app-ui-test-startup-{stamp}")),
        );
        // The marks file has to be known before the app is made: the
        // start script is in the settings, and the settings are read
        // when the app is made.
        let folder = paths.data_dir().to_path_buf();
        std::fs::create_dir_all(&folder).expect("the folder is there");
        let marks = folder.join("start.txt");

        let db = Db::open_in_memory().expect("db");
        let store = AccountStore::new(&db);
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.id = "acct-ui-1".to_string();
        account.status = "ready".to_string();
        store.upsert(&account).expect("the account is saved");

        // "Ready starts the capture when it becomes active."
        let mut config = AppConfig::default();
        let ready = config
            .statuses
            .iter_mut()
            .find(|status| status.id == "ready")
            .expect("the status is there");
        ready.start_script = mark_command(&marks);
        ready.script_trigger = EnterTrigger::Enter;

        let sessions = SessionRegistry::new();
        let (bus, receiver) = CallBus::new();
        let app = QSoftphoneApp::new(
            paths,
            db,
            config,
            tokio::runtime::Handle::current(),
            sessions,
            bus,
            receiver,
        );

        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not start with the app"
        );
        assert!(
            app.status.contains("Starting the capture"),
            "the app did not say that it started the capture: {}",
            app.status
        );
    }

    /// The capture stops when the app closes: a capture that was
    /// started when the agent became ready is stopped before the
    /// process goes.
    #[tokio::test]
    async fn the_capture_stops_when_the_app_closes() {
        let (mut app, _bus) = build_app_in_own_folder("exit", tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        let marks = marks_file(&app, "stop.txt");
        status_with_scripts(&mut app, "ready", "", &mark_command(&marks));
        app.set_account_status(&account_id, "ready");

        // The window goes.
        app.leave_everything();

        assert_eq!(
            wait_for_marks(&marks, 1, 10_000),
            1,
            "the capture did not stop at the closing of the app"
        );
    }

    /// The settings page has the action and the two scripts: what the
    /// softphone does, what starts the capture, and what stops it.
    #[tokio::test]
    async fn the_settings_page_has_the_action_and_the_scripts() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        let output = frame(&mut app, &ctx);

        // The statuses are at the bottom of the page, and what is
        // below the fold is not painted — but it is in the tree that
        // a screen reader gets, and that is where it is looked for.
        assert!(
            text_at(&output, "When set").is_some(),
            "the settings page does not say what the softphone does:\n{}",
            screen_text(&output)
        );
        assert!(
            text_at(&output, "Start script").is_some(),
            "the settings page has no way to start the capture:\n{}",
            screen_text(&output)
        );
        assert!(
            text_at(&output, "Stop script").is_some(),
            "the settings page has no way to stop the capture:\n{}",
            screen_text(&output)
        );
    }

    /// A settings file of M6.14 — the action in four flat fields —
    /// still opens, and what it holds is the action of the status.
    #[tokio::test]
    async fn the_settings_file_of_an_older_build_still_opens() {
        let paths = AppPaths::under(std::env::temp_dir().join("qsoftphone-app-ui-test-old-shape"));
        std::fs::create_dir_all(paths.config_dir()).expect("the folder is there");
        let file = paths.config_file();
        std::fs::write(
            &file,
            r#"{"version":1,"statuses":[
                 {"id":"ready","name":"Ready","actionKind":"dial","actionValue":"101"}
               ]}"#,
        )
        .expect("the file is written");

        let config = AppConfig::load(&file).expect("the settings file reads");
        let ready = config.status("ready").expect("the status is there");
        assert_eq!(ready.enter_action(), StatusAction::Dial("101".to_string()));
        assert!(
            !ready.has_start_script(),
            "the old shape had no capture, and it has none"
        );
        assert!(!ready.has_stop_script());
    }

    /// The close button puts the app in the tray instead of ending it.
    ///
    /// An app that hides itself has to say where it went, and the tray
    /// icon does — the menu has **Quit**.
    #[tokio::test]
    async fn the_close_button_puts_the_app_in_the_tray() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let hid = app.on_close_requested(&ctx);
        let output = frame(&mut app, &ctx);

        assert!(hid, "the close ended the app instead of hiding it");
        assert!(app.hidden, "the app does not know it is in the tray");
        assert!(
            cancelled_the_close(&output),
            "the close was not cancelled: the app would have ended"
        );
        assert!(
            asked_for_visibility(&output, false),
            "the window was not hidden"
        );
    }

    /// Without a tray there is nowhere to hide to, so the close ends the
    /// app — the way it always did.
    #[tokio::test]
    async fn without_a_tray_the_close_ends_the_app() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        // The app without a tray: the icon could not be made.
        app.tray = None;
        let ctx = egui::Context::default();

        let hid = app.on_close_requested(&ctx);
        let output = frame(&mut app, &ctx);

        assert!(!hid, "the app hid itself with nowhere to be found");
        assert!(!app.hidden, "the app is hidden and cannot be reached");
        assert!(
            !cancelled_the_close(&output),
            "the close was cancelled: the app cannot be quit"
        );
    }

    /// A call that comes in while the app is in the tray does **not**
    /// take the window.
    ///
    /// The call is said in the **call bar**: a small window in the
    /// corner of the screen, with **Answer** and **Decline** on it.
    /// The app's own window comes back when the call is answered —
    /// that is where the talk happens.
    #[tokio::test]
    async fn a_call_that_comes_in_does_not_take_the_window() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The app is in the tray.
        app.hidden = true;

        // And a call comes in.
        bus.publish("acct-ui-1", incoming_event());
        let output = frame(&mut app, &ctx);

        assert!(app.hidden, "the window came back for the call");
        assert!(
            !asked_for_visibility(&output, true),
            "the app did ask for the window"
        );
        assert!(app.call_bar.is_open(), "the bar did not open for the call");
    }

    /// A call that comes in while the app is in the tray opens the
    /// **call bar** — even when the window is not drawn.
    ///
    /// eframe gives a hidden window the app's *logic* and nothing else:
    /// there is nothing to draw on a window that nobody can see. So
    /// everything that has to happen while the app is in the tray has
    /// to happen there. If it does not, the app in the tray is an app
    /// that hears nothing — the call comes in, and nothing says so.
    #[tokio::test]
    async fn a_call_opens_the_call_bar_while_the_window_is_not_drawn() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The app is in the tray.
        app.hidden = true;

        // And a call comes in.
        bus.publish("acct-ui-1", incoming_event());

        // The window is not drawn: only the logic runs, the way eframe
        // runs it for a hidden window.
        ctx.set_embed_viewports(false);
        let output = ctx.run_logic(&egui::RawInput::default(), |ctx| app.think(ctx));

        assert!(
            app.call_bar.is_open(),
            "the bar did not open for the call: the app in the tray heard nothing"
        );
        // And the bar's own window is put on the screen: that is a
        // command to the bar, and a command is the one thing that
        // reaches a window while nothing is being drawn.
        assert!(
            output
                .viewport_commands
                .get(&callbar::viewport_id())
                .is_some_and(|commands| {
                    commands
                        .iter()
                        .any(|command| matches!(command, egui::ViewportCommand::Visible(true)))
                }),
            "the bar was not put on the screen"
        );
    }

    /// The menu of the tray does what it says.
    ///
    /// **Show** brings the window back, and **Quit** ends the app: the
    /// app that hides itself has to say where it went, and the tray
    /// menu is where it says it.
    #[tokio::test]
    async fn the_tray_menu_does_what_it_says() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The app is in the tray.
        app.hidden = true;
        frame(&mut app, &ctx);

        // The user asks for the window back.
        app.tray.as_ref().expect("the tray").ask(TrayAction::Show);
        let output = frame(&mut app, &ctx);
        assert!(!app.hidden, "the window did not come back");
        assert!(
            asked_for_visibility(&output, true),
            "the app did not ask for the window"
        );

        // The user asks for the app to end.
        app.tray.as_ref().expect("the tray").ask(TrayAction::Quit);
        let output = frame(&mut app, &ctx);
        assert!(app.quitting, "the app did not hear the quit");
        assert!(
            !cancelled_the_close(&output),
            "the close was cancelled: the app cannot be quit"
        );
    }

    /// The tray icon says what the app is doing.
    #[tokio::test]
    async fn the_tray_icon_says_what_the_app_is_doing() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // Nothing has been registered yet: the icon is grey.
        frame(&mut app, &ctx);
        assert_eq!(
            app.tray.as_ref().expect("the tray").state(),
            TrayState::Idle,
            "the icon says the app is ready when it is not registered"
        );

        // A call is waiting: the icon is amber.
        let mut ringing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        ringing.user = "104".to_string();
        ringing.call_id = "call-waiting".to_string();
        ringing.call_direction = Some(Direction::Outgoing);
        ringing.call_state = "ringing".to_string();
        ringing.callee = "sip:105@example.com".to_string();
        bus.publish("acct-ui-1", ringing);
        frame(&mut app, &ctx);

        assert_eq!(
            app.tray.as_ref().expect("the tray").state(),
            TrayState::Calling,
            "the icon does not say that a call is waiting"
        );
    }

    /// A call that comes in while the app is in the tray opens the call
    /// bar.
    ///
    /// The bar says who is calling, in a window of its own: the app's
    /// window is in the tray, and the user cannot see it.
    #[tokio::test]
    async fn a_call_that_comes_in_while_the_app_is_in_the_tray_opens_the_call_bar() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The app is in the tray.
        app.hidden = true;

        // And a call comes in.
        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);

        assert!(app.call_bar.is_open(), "the bar did not open for the call");
        let view = app.call_bar.view();
        assert_eq!(view.caller, "Alice", "the bar does not name the caller");
        assert_eq!(view.number, "6666", "the bar does not name the number");
    }

    /// A call that comes in while the window is **minimized** opens the
    /// call bar.
    ///
    /// The window is on the taskbar, where nobody looks: the call has to
    /// say itself in a window of its own, the same as when the app is in
    /// the tray.
    #[tokio::test]
    async fn a_call_opens_the_call_bar_while_the_window_is_minimized() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The window is minimized.
        let mut input = egui::RawInput::default();
        input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                minimized: Some(true),
                ..Default::default()
            },
        );

        // And a call comes in.
        bus.publish("acct-ui-1", incoming_event());
        frame_with(&mut app, &ctx, input);

        assert!(
            app.call_bar.is_open(),
            "the bar did not open: a minimized window is a window nobody sees"
        );
    }

    /// The bar is for the app in the tray.
    ///
    /// When the window is on the screen, the call page says who is
    /// calling already — two windows saying the same thing is one
    /// window too many.
    #[tokio::test]
    async fn the_call_bar_stays_away_when_the_window_is_on_the_screen() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);

        assert!(!app.call_bar.is_open(), "the bar opened over the window");
    }

    /// Answering in the bar brings the window back.
    ///
    /// The user is going to talk, and the call page is where the talk
    /// happens.
    #[tokio::test]
    async fn answering_in_the_call_bar_brings_the_window_back() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.hidden = true;
        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.call_bar.is_open(), "the bar did not open for the call");

        app.call_bar.ask(CallBarAction::Answer);
        let output = frame(&mut app, &ctx);

        assert!(!app.hidden, "the window did not come back for the call");
        assert!(
            asked_for_visibility(&output, true),
            "the app did not ask for the window"
        );
        assert!(!app.call_bar.is_open(), "the bar is still on the screen");
    }

    /// Declining in the bar leaves the app in the tray.
    ///
    /// The call is turned down: there is nothing to talk about, and the
    /// window stays where it was.
    #[tokio::test]
    async fn declining_in_the_call_bar_leaves_the_app_in_the_tray() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.hidden = true;
        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.call_bar.is_open(), "the bar did not open for the call");

        app.call_bar.ask(CallBarAction::Decline);
        frame(&mut app, &ctx);

        assert!(
            app.hidden,
            "the window came back for a call that was turned down"
        );
        assert!(!app.call_bar.is_open(), "the bar is still on the screen");
    }

    /// A call the user has ignored does not get the bar again.
    ///
    /// The **✕** says "leave it ringing": the bar goes away, and it
    /// does not come back by itself. A bar that keeps coming back is a
    /// bar nobody can get rid of.
    #[tokio::test]
    async fn a_call_the_user_ignored_does_not_get_the_bar_again() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.hidden = true;
        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.call_bar.is_open(), "the bar did not open for the call");

        app.call_bar.ask(CallBarAction::Ignore);
        frame(&mut app, &ctx);
        assert!(!app.call_bar.is_open(), "the bar did not go away");

        // The call is still ringing, and the bar stays away.
        frame(&mut app, &ctx);
        assert!(!app.call_bar.is_open(), "the bar came back on its own");
    }

    /// The tray says who is calling.
    ///
    /// The icon says that a call is waiting; the tooltip says **who**.
    /// The user finds out without opening anything.
    #[tokio::test]
    async fn the_tray_tooltip_names_the_caller() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        frame(&mut app, &ctx);
        assert_eq!(
            app.tray.as_ref().expect("the tray").tooltip(),
            "qsoftphone — not registered"
        );

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);

        assert_eq!(
            app.tray.as_ref().expect("the tray").tooltip(),
            "qsoftphone — Alice (6666)",
            "the tray does not say who is calling"
        );
    }

    /// A frame draws without a panic.
    #[tokio::test]
    async fn a_frame_draws_without_a_panic() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        let output = frame(&mut app, &ctx);
        // egui laid the window out and drew something.
        assert!(!output.shapes.is_empty(), "the frame drew nothing");
        assert!(
            output.platform_output.commands.is_empty(),
            "the frame asked the backend to do something"
        );
    }

    #[tokio::test]
    async fn the_account_page_draws_too() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.view = View::Account;
        let output = frame(&mut app, &ctx);
        assert!(!output.shapes.is_empty(), "the frame drew nothing");
    }

    #[tokio::test]
    async fn the_lamps_are_in_the_left_panel_below_the_accounts() {
        // The Busy Lamp Field: the lights that say whether the people
        // are free. They are in the left panel, under the accounts.
        let (mut app, _bus, sessions) = build_app_with_sessions(
            Db::open_in_memory().expect("db"),
            tokio::runtime::Handle::current(),
        );
        let ctx = egui::Context::default();

        // A session, so the lamp has somewhere to live.
        let token = qsoftphone_sip::CancellationToken::new();
        let endpoint =
            qsoftphone_sip::build_endpoint(qsoftphone_sip::Transport::Udp, 0, token, None)
                .await
                .expect("endpoint");
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.id = "acct-ui-1".to_string();
        let session = qsoftphone_sip::AccountSession::new(
            account,
            endpoint,
            qsoftphone_sip::PublicAddress::default(),
            sessions.media_config_handle(),
            sessions.video_config_handle(),
            sessions.auto_answer_handle(),
        );
        sessions.insert("acct-ui-1", session);

        // The account watches an extension, and the number to dial for
        // it is **not** the extension.
        app.accounts[0].blf_extensions = vec![BlfEntry {
            watch: "105".to_string(),
            dial: "00105".to_string(),
        }];
        app.load_selected();

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("EXTENSIONS"),
            "the panel has no lamp section:\n{text}"
        );
        assert!(
            text.contains("105"),
            "the lamp is not in the panel:\n{text}"
        );
        assert!(
            text.contains("00105"),
            "the panel does not say what the lamp dials:\n{text}"
        );
        assert!(
            text.contains("unknown"),
            "the lamp does not say what it knows:\n{text}"
        );
    }

    #[tokio::test]
    async fn an_extension_with_no_subscription_is_still_a_speed_dial() {
        // The list is the account's **watched extensions**, not the
        // live subscriptions: an extension whose subscription has not
        // been established is still on the list, and it is still a
        // speed dial. That is what a lamp on a speed dial is.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].blf_extensions = vec![BlfEntry {
            watch: "105".to_string(),
            dial: "00105".to_string(),
        }];
        app.load_selected();

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("105"),
            "the extension is not on the list:\n{text}"
        );
        assert!(
            text.contains("00105"),
            "the list does not say what it dials:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_account_page_says_when_no_extension_is_watched() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("No extensions are being watched"),
            "the panel does not say that there is nothing to watch:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_account_editor_takes_the_watched_extensions() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].blf_extensions = vec![
            BlfEntry {
                watch: "101".to_string(),
                dial: "00101".to_string(),
            },
            BlfEntry {
                watch: "102".to_string(),
                dial: String::new(),
            },
        ];
        reload_the_editor(&mut app);
        app.view = View::Account;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("WATCHED EXTENSIONS"),
            "the account page has no field for the watched extensions:\n{text}"
        );

        // The lamps are a block of their own, folded away until they
        // are asked for.
        open_block(&mut app, &ctx, "WATCHED EXTENSIONS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("101"),
            "the watched extension is not shown as it was set:\n{text}"
        );
        assert!(
            text.contains("00101"),
            "the number to dial is not shown:\n{text}"
        );
    }

    /// A session with a lamp for an extension.
    ///
    /// The lamp needs a session of its own: a subscription needs
    /// somewhere to live, and the session is where the lamps are.
    async fn session_with_lamp(
        sessions: &SessionRegistry,
        account: &Account,
        extension: &str,
    ) -> Arc<qsoftphone_sip::AccountSession> {
        let token = qsoftphone_sip::CancellationToken::new();
        let endpoint =
            qsoftphone_sip::build_endpoint(qsoftphone_sip::Transport::Udp, 0, token, None)
                .await
                .expect("endpoint");
        let session = qsoftphone_sip::AccountSession::new(
            account.clone(),
            endpoint,
            qsoftphone_sip::PublicAddress::default(),
            sessions.media_config_handle(),
            sessions.video_config_handle(),
            sessions.auto_answer_handle(),
        );
        session.remember_blf(qsoftphone_sip::blf::BlfSubscription {
            extension: extension.to_string(),
            aor: format!("sip:{extension}@{}", account.registrar),
            dial: extension.to_string(),
            dialog: qsoftphone_sip::blf::BlfHandle {
                call_id: format!("blf-dialog-{extension}"),
                from_tag: "ftag".to_string(),
                to_tag: String::new(),
                cseq: 1,
            },
            presence: qsoftphone_sip::blf::BlfHandle {
                call_id: format!("blf-presence-{extension}"),
                from_tag: "ftag".to_string(),
                to_tag: String::new(),
                cseq: 1,
            },
            tracker: qsoftphone_core::sip::blf::Tracker::new(),
        });
        sessions.insert(&account.id, session.clone());
        session
    }

    /// A `dialog-info` document that puts the extension in a state.
    fn dialog_info(
        extension: &str,
        state: qsoftphone_core::sip::blf::DialogState,
    ) -> qsoftphone_core::sip::blf::DialogInfo {
        qsoftphone_core::sip::blf::DialogInfo {
            entity: format!("sip:{extension}@example.com"),
            state: "full".to_string(),
            dialogs: vec![qsoftphone_core::sip::blf::Dialog {
                id: "1".to_string(),
                state,
            }],
        }
    }

    /// The lamp says the extension is ringing.
    fn ring(session: &qsoftphone_sip::AccountSession, extension: &str) {
        let state = session.apply_blf(
            &format!("blf-dialog-{extension}"),
            &dialog_info(extension, qsoftphone_core::sip::blf::DialogState::Trying),
        );
        assert_eq!(
            state,
            Some(BlfState::Ringing),
            "the lamp does not say that the extension is ringing"
        );
    }

    /// The lamp says the extension is free.
    fn free(session: &qsoftphone_sip::AccountSession, extension: &str) {
        session.apply_blf(
            &format!("blf-dialog-{extension}"),
            &dialog_info(
                extension,
                qsoftphone_core::sip::blf::DialogState::Terminated,
            ),
        );
    }

    /// The lamp says the extension is on a call.
    ///
    /// This is what Asterisk sends for an extension that is ringing
    /// **while it is already in use**: `confirmed`, not `early`.
    fn busy(session: &qsoftphone_sip::AccountSession, extension: &str) {
        let state = session.apply_blf(
            &format!("blf-dialog-{extension}"),
            &dialog_info(extension, qsoftphone_core::sip::blf::DialogState::Confirmed),
        );
        assert_eq!(
            state,
            Some(BlfState::Busy),
            "the lamp does not say that the extension is on a call"
        );
    }

    /// An app with one account that watches an extension.
    ///
    /// The bus is handed back as well: the app's own calls arrive on
    /// it, and whether a press on the lamp picks the call up depends
    /// on the calls the app already has.
    async fn app_that_watches(
        prefix: &str,
        watch: &str,
    ) -> (
        QSoftphoneApp,
        Arc<qsoftphone_sip::AccountSession>,
        egui::Context,
        CallBus,
    ) {
        let (mut app, bus, sessions) = build_app_with_sessions(
            Db::open_in_memory().expect("db"),
            tokio::runtime::Handle::current(),
        );
        let ctx = egui::Context::default();

        let mut account = app.accounts[0].clone();
        account.blf_extensions = vec![BlfEntry {
            watch: watch.to_string(),
            dial: String::new(),
        }];
        account.blf_pickup_prefix = prefix.to_string();
        app.accounts[0] = account.clone();

        let session = session_with_lamp(&sessions, &account, watch).await;
        (app, session, ctx, bus)
    }

    #[tokio::test]
    async fn a_lamp_that_starts_ringing_does_nothing_on_its_own() {
        // The app does not dial a call the user did not ask for: a
        // softphone that answers other people's calls on its own is a
        // softphone nobody leaves running.
        let (mut app, session, ctx, _bus) = app_that_watches("*8", "105").await;

        ring(&session, "105");
        frame(&mut app, &ctx);
        frame(&mut app, &ctx);

        assert_eq!(
            app.dial_number, "",
            "the app dialled a call nobody asked for: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_a_ringing_lamp_picks_the_call_up() {
        // The lamp is the button, and a lamp that is ringing is a call
        // to take over: the press dials the pickup number — the prefix
        // and the extension.
        let (mut app, session, ctx, _bus) = app_that_watches("*8", "105").await;
        ctx.enable_accesskit();

        ring(&session, "105");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "105").expect("the panel has no lamp for 105");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "*8105",
            "pressing the lamp did not dial the pickup number: {}",
            app.status
        );
        assert!(
            app.status.contains("*8105"),
            "the status line does not say what was dialled: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_a_free_lamp_calls_the_extension() {
        // A lamp that is not ringing is a speed dial: the press dials
        // the number the account has for it, the way it always did.
        let (mut app, session, ctx, _bus) = app_that_watches("*8", "105").await;
        ctx.enable_accesskit();

        free(&session, "105");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "105").expect("the panel has no lamp for 105");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "105",
            "pressing a free lamp did not call the extension: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_a_busy_lamp_calls_the_extension() {
        // A lamp that says *busy* is somebody's call in progress, and a
        // directed pickup would take that call away from them: the
        // press calls the extension, the way it always did.
        let (mut app, session, ctx, _bus) = app_that_watches("*8", "105").await;
        ctx.enable_accesskit();

        busy(&session, "105");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "105").expect("the panel has no lamp for 105");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "105",
            "pressing a busy lamp took somebody's call: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_a_ringing_lamp_without_a_prefix_calls_the_extension() {
        // No prefix, no pickup: the feature is off until the user says
        // which feature code the server uses.
        let (mut app, session, ctx, _bus) = app_that_watches("", "105").await;
        ctx.enable_accesskit();

        ring(&session, "105");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "105").expect("the panel has no lamp for 105");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "105",
            "the call was picked up without a prefix: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_your_own_ringing_lamp_does_not_pick_it_up() {
        // An account that watches itself is an accident, not a wish: the
        // lamp is talking about the app's own calls, and the pickup
        // that follows is the app picking up its own call.
        let (mut app, session, ctx, _bus) = app_that_watches("*8", "104").await;
        ctx.enable_accesskit();

        ring(&session, "104");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "104").expect("the panel has no lamp for 104");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "104",
            "the app picked up its own extension: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn pressing_a_ringing_lamp_you_are_already_in_does_not_pick_it_up() {
        // The lamp is busy because the app is talking to it: a pickup
        // would be picking up the call the app is already in.
        let (mut app, session, ctx, bus) = app_that_watches("*8", "105").await;
        ctx.enable_accesskit();

        // The app calls 105 itself.
        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.user = "104".to_string();
        outgoing.call_id = "call-to-105".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "sip:105@example.com".to_string();
        outgoing.dialed_number = "105".to_string();
        bus.publish("acct-ui-1", outgoing);
        frame(&mut app, &ctx);

        ring(&session, "105");
        let output = frame(&mut app, &ctx);
        let lamp = button_at(&output, "105").expect("the panel has no lamp for 105");
        click_at(&mut app, &ctx, lamp);

        assert_eq!(
            app.dial_number, "105",
            "the app picked up a call it is already in: {}",
            app.status
        );
    }
    #[tokio::test]
    async fn pressing_a_line_that_is_on_hold_brings_the_call_back() {
        // The line is the button: a call that waits is a call the user
        // picks, and picking it takes it off the hold.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        // Alice is calling and is on hold.
        let mut incoming = CallEvent::new(CallEventType::IncomingCall);
        incoming.user = "104".to_string();
        incoming.call_id = "call-alice".to_string();
        incoming.call_direction = Some(Direction::Incoming);
        incoming.call_state = "ringing".to_string();
        incoming.caller = "sip:alice@example.com".to_string();
        incoming.caller_id = "Alice".to_string();
        bus.publish("acct-ui-1", incoming);
        let mut alice_answered = CallEvent::new(CallEventType::CallAnswered);
        alice_answered.user = "104".to_string();
        alice_answered.call_id = "call-alice".to_string();
        alice_answered.call_direction = Some(Direction::Incoming);
        alice_answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", alice_answered);
        let mut alice_held = CallEvent::new(CallEventType::CallOnHold);
        alice_held.user = "104".to_string();
        alice_held.call_id = "call-alice".to_string();
        alice_held.call_direction = Some(Direction::Incoming);
        alice_held.call_state = "onhold".to_string();
        alice_held.caller = "sip:alice@example.com".to_string();
        alice_held.caller_id = "Alice".to_string();
        bus.publish("acct-ui-1", alice_held);

        // And Bob is the call the user is talking to.
        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.user = "104".to_string();
        outgoing.call_id = "call-bob".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "sip:bob@example.com".to_string();
        bus.publish("acct-ui-1", outgoing);
        let mut bob_answered = CallEvent::new(CallEventType::CallAnswered);
        bob_answered.user = "104".to_string();
        bob_answered.call_id = "call-bob".to_string();
        bob_answered.call_direction = Some(Direction::Outgoing);
        bob_answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", bob_answered);

        let output = frame(&mut app, &ctx);
        let row = button_at(&output, "←  Alice").expect("the call list has no row for Alice");
        click_at(&mut app, &ctx, row);

        // The call is asked to come back.
        assert!(
            app.status.to_lowercase().contains("resum"),
            "pressing the line did not bring the call back: {}",
            app.status
        );
        assert!(
            app.status.contains("alice"),
            "the status does not say which call came back: {}",
            app.status
        );
        assert!(
            !app.call_views["call-alice"].hold_requested,
            "the call is still held after the user pressed its line"
        );
        // And the other line waits, the way it does when a call is
        // answered: two lines that talk at once is a call nobody can
        // follow.
        assert!(
            app.call_views["call-bob"].hold_requested,
            "the other line was not put on hold"
        );
    }

    #[tokio::test]
    async fn a_call_that_was_refused_says_what_the_server_said() {
        // The pickup code does not exist, the extension is busy, the
        // transfer was rejected: the user has to know **which**, or the
        // app is guessing on their behalf. "Ready." after a 404 is a
        // lie — nothing is ready.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.user = "104".to_string();
        outgoing.call_id = "call-pickup".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "sip:*8105@193.178.169.164:5161".to_string();
        outgoing.dialed_number = "*8105".to_string();
        bus.publish("acct-ui-1", outgoing);
        frame(&mut app, &ctx);

        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.user = "104".to_string();
        ended.call_id = "call-pickup".to_string();
        ended.call_direction = Some(Direction::Outgoing);
        ended.call_state = "ended".to_string();
        ended.callee = "sip:*8105@193.178.169.164:5161".to_string();
        ended.sip_code = 404;
        ended.hangup_cause = "404 Not Found".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        assert!(
            app.status.contains("404"),
            "the status line does not say the code: {}",
            app.status
        );
        assert!(
            app.status.contains("Not Found"),
            "the status line does not say what the server said: {}",
            app.status
        );
        assert!(
            app.status.contains("*8105"),
            "the status line does not say which call failed: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn a_refused_incoming_call_says_where_it_came_from() {
        // The call came **from** the peer: it was not dialled to them,
        // and a status line that says otherwise is the app guessing.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut incoming = CallEvent::new(CallEventType::IncomingCall);
        incoming.user = "104".to_string();
        incoming.call_id = "call-from-alice".to_string();
        incoming.call_direction = Some(Direction::Incoming);
        incoming.call_state = "ringing".to_string();
        incoming.caller = "sip:alice@example.com".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.user = "104".to_string();
        ended.call_id = "call-from-alice".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        ended.caller = "sip:alice@example.com".to_string();
        ended.sip_code = 486;
        ended.hangup_cause = "Busy Here".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        assert!(
            app.status.contains("from alice"),
            "the status line does not say where the call came from: {}",
            app.status
        );
        assert!(
            app.status.contains("486 Busy Here"),
            "the status line does not say what the server said: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn a_call_that_ended_the_ordinary_way_says_nothing() {
        // A call that was hung up is not news: the status line goes
        // back to what it says when there is nothing to say.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.user = "104".to_string();
        outgoing.call_id = "call-1".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "sip:105@example.com".to_string();
        bus.publish("acct-ui-1", outgoing);
        frame(&mut app, &ctx);

        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.user = "104".to_string();
        ended.call_id = "call-1".to_string();
        ended.call_direction = Some(Direction::Outgoing);
        ended.call_state = "ended".to_string();
        ended.callee = "sip:105@example.com".to_string();
        ended.sip_code = 200;
        ended.hangup_cause = "OK".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        assert_eq!(
            app.status, "Ready.",
            "the status line is talking about a call that ended"
        );
    }

    #[tokio::test]
    async fn the_watched_extensions_offer_the_pickup_prefix() {
        // The prefix lives with the watched extensions: it is the
        // number that picks a call up, and it is the Yealink's way.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].blf_extensions = vec![BlfEntry {
            watch: "101".to_string(),
            dial: String::new(),
        }];
        reload_the_editor(&mut app);
        app.view = View::Account;

        open_block(&mut app, &ctx, "WATCHED EXTENSIONS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Pick up a call that is ringing"),
            "the account page does not offer the pickup:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_pickup_prefix_is_saved_with_the_account() {
        // The prefix is a feature code of the server: an account that
        // loses it stops picking up calls.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].blf_extensions = vec![BlfEntry {
            watch: "101".to_string(),
            dial: String::new(),
        }];
        reload_the_editor(&mut app);
        app.view = View::Account;

        // The user types the prefix into the form.
        open_block(&mut app, &ctx, "WATCHED EXTENSIONS");
        let account = app.accounts[0].clone();
        let draft = app.draft_of(&account);
        draft.blf_pickup_prefix = "**".to_string();

        let id = app.accounts[0].id.clone();
        app.save_account(&id);

        let stored = AccountStore::new(&app.db)
            .get(&app.accounts[0].id)
            .expect("the account is in the store")
            .expect("the account is there");
        assert_eq!(
            stored.blf_pickup_prefix, "**",
            "the pickup prefix was not saved"
        );
    }

    #[tokio::test]
    async fn every_account_is_a_group_and_the_second_one_is_folded_away() {
        // The user's report: the account page showed the selected
        // account and nothing else, so the second account could not be
        // looked at.
        //
        // Every account is a group now. The selected one is open, the
        // others are folded to their title — and they keep all their
        // fields, a click away.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.view = View::Account;

        settle(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Office"),
            "the first account is not on the page:\n{text}"
        );
        assert!(
            text.contains("Home"),
            "the second account is not on the page:\n{text}"
        );
        assert!(
            !text.contains("home.example"),
            "the second account's fields are on the page:\n{text}"
        );
        assert!(
            text.contains("office.example"),
            "the first account's fields are not on the page:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_title_of_an_account_picks_it_and_opens_its_group() {
        // The account the user picks is the one they are working on:
        // its group opens with it, and its fields are there.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.view = View::Account;

        settle(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let title = text_at(&output, "Home").expect("the second account has no title");
        click_at(&mut app, &ctx, title);
        settle(&mut app, &ctx);

        assert_eq!(
            app.selected_account().map(|account| account.id.as_str()),
            Some("acct-ui-2"),
            "the account was not picked"
        );
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("home.example"),
            "the second account's fields did not open:\n{text}"
        );
        assert!(
            !text.contains("office.example"),
            "the first account's fields did not fold away:\n{text}"
        );
    }

    #[tokio::test]
    async fn an_account_keeps_a_form_of_its_own() {
        // Two accounts, two forms: a field typed in one is never
        // written into the other.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        app.view = View::Account;

        // The second account's form is a form of its own.
        let second = account_by_id(&app, "acct-ui-2");
        app.draft_of(&second).label = "Second".to_string();
        assert_eq!(
            app.edit_accounts["acct-ui-1"].label, "Office",
            "the other account's form was written into"
        );
        assert_eq!(app.edit_accounts["acct-ui-2"].label, "Second");
    }

    #[tokio::test]
    async fn saving_one_account_does_not_touch_the_other() {
        // The store is the truth: saving the first account leaves the
        // second one exactly as it was.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        app.view = View::Account;

        let first = account_by_id(&app, "acct-ui-1");
        app.draft_of(&first).domain = "office.example".to_string();
        app.save_account("acct-ui-1");

        let first = account_by_id(&app, "acct-ui-1");
        let second = account_by_id(&app, "acct-ui-2");
        assert_eq!(first.domain, "office.example", "the account was not saved");
        assert_eq!(
            second.domain, "home.example",
            "the other account was written into"
        );
    }

    #[tokio::test]
    async fn every_lamp_says_which_account_watches_it() {
        // The lamps of every account are in the panel, and each of them
        // says whose lamp it is — by the account's number, the same
        // number the list of accounts gives it.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        account_by_id_mut(&mut app, "acct-ui-1").blf_extensions = vec![BlfEntry {
            watch: "105".to_string(),
            dial: String::new(),
        }];
        account_by_id_mut(&mut app, "acct-ui-2").blf_extensions = vec![BlfEntry {
            watch: "106".to_string(),
            dial: String::new(),
        }];

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("105") && text.contains("106"),
            "the lamps of both accounts are not in the panel:\n{text}"
        );
        // The row is: the lamp, the account's number, the extension,
        // the lamp's number and what the lamp says.
        let office = app
            .accounts
            .iter()
            .position(|account| account.id == "acct-ui-1")
            .expect("the office account is gone")
            + 1;
        let home = app
            .accounts
            .iter()
            .position(|account| account.id == "acct-ui-2")
            .expect("the home account is gone")
            + 1;
        assert_eq!(
            line_before(&text, "105"),
            Some(office.to_string()),
            "the first account's lamp does not say whose it is:\n{text}"
        );
        assert_eq!(
            line_before(&text, "106"),
            Some(home.to_string()),
            "the second account's lamp does not say whose it is:\n{text}"
        );
        assert_eq!(
            line_after(&text, "105").as_deref(),
            Some("1"),
            "the first account's lamp is not numbered:\n{text}"
        );
        assert_eq!(
            line_after(&text, "106").as_deref(),
            Some("1"),
            "the second account's lamp is not numbered:\n{text}"
        );
        assert!(
            !text.contains("from acc"),
            "the lamp still says where it comes from:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_accounts_are_numbered() {
        // Two accounts that are both called "104" are two accounts the
        // user cannot tell apart — and a number is a name they can both
        // say out loud.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        // The store lists the accounts by label, so the numbers follow
        // that order — and each account gets the number of its row.
        let first = account_name(&account_by_id(&app, &app.accounts[0].id));
        let second = account_name(&account_by_id(&app, &app.accounts[1].id));
        assert!(
            text.contains(&format!("1  {first}")),
            "the first account has no number:\n{text}"
        );
        assert!(
            text.contains(&format!("2  {second}")),
            "the second account has no number:\n{text}"
        );
    }

    #[tokio::test]
    async fn every_lamp_is_numbered_in_its_own_account() {
        // Each account counts its own lamps: the second account's
        // first lamp is 1, like the first account's first lamp.
        let (mut app, _bus) = build_app_with_two_accounts(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        account_by_id_mut(&mut app, "acct-ui-1").blf_extensions = vec![
            BlfEntry {
                watch: "201".to_string(),
                dial: String::new(),
            },
            BlfEntry {
                watch: "202".to_string(),
                dial: String::new(),
            },
        ];
        account_by_id_mut(&mut app, "acct-ui-2").blf_extensions = vec![BlfEntry {
            watch: "203".to_string(),
            dial: String::new(),
        }];

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert_eq!(
            line_after(&text, "201").as_deref(),
            Some("1"),
            "the first lamp of the first account is not numbered:\n{text}"
        );
        assert_eq!(
            line_after(&text, "202").as_deref(),
            Some("2"),
            "the second lamp of the first account is not numbered:\n{text}"
        );
        assert_eq!(
            line_after(&text, "203").as_deref(),
            Some("1"),
            "the first lamp of the second account is not numbered:\n{text}"
        );
    }

    #[tokio::test]
    async fn an_account_is_made_with_the_four_settings() {
        // The domain, the proxy and the two header names are what an
        // account is made with — and the form that makes it says them.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.view = View::Account;

        // Fill the form in **before** it is opened: a text edit holds
        // the text it was given the first time it is drawn, and a value
        // written into the form afterwards is the value the edit
        // remembers, not the one on the screen.
        app.new_account.label = "Branch".to_string();
        app.new_account.registrar = "sip.example.com:5060".to_string();
        app.new_account.domain = "example.com".to_string();
        app.new_account.outbound_proxy = "sbc.example.com:5080".to_string();
        app.new_account.caller_id_header = "X-Caller".to_string();
        app.new_account.dialed_number_header = "X-Dialled".to_string();

        // Open the form: the **+ Add** button in the left panel.
        let output = frame(&mut app, &ctx);
        let add = button_at(&output, "+ Add").expect("the left panel has no add button");
        click_at(&mut app, &ctx, add);
        settle(&mut app, &ctx);

        // The form says all four of them.
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        for field in [
            "Domain",
            "Outbound proxy",
            "Caller name header",
            "Dialled number header",
        ] {
            assert!(
                text.contains(field),
                "the form has no {field} field:\n{text}"
            );
        }

        // And make the account.
        let make = button_at(&output, "Add").expect("the form has no add button");
        click_at(&mut app, &ctx, make);

        let made = app
            .accounts
            .iter()
            .find(|account| account.label == "Branch")
            .expect("the account was not made");
        assert_eq!(made.domain, "example.com", "the domain was lost");
        assert_eq!(
            made.outbound_proxy, "sbc.example.com:5080",
            "the outbound proxy was lost"
        );
        assert_eq!(
            made.caller_id_header, "X-Caller",
            "the caller name header was lost"
        );
        assert_eq!(
            made.dialed_number_header, "X-Dialled",
            "the dialled number header was lost"
        );
    }

    #[test]
    fn a_watched_extension_without_a_dial_number_dials_itself() {
        // The ordinary case: the lamp is dialled as the extension.
        let entry = BlfEntry {
            watch: "101".to_string(),
            dial: String::new(),
        };
        assert_eq!(entry.dial_target(), "101");

        // And the case it exists for: the extension is watched, and
        // something else is dialled for it.
        let entry = BlfEntry {
            watch: "101".to_string(),
            dial: "00101".to_string(),
        };
        assert_eq!(entry.dial_target(), "00101");
    }

    #[test]
    fn a_watched_extension_with_no_extension_is_dropped() {
        // A row with no extension is not a watch.
        let entries = vec![
            BlfEntry {
                watch: String::new(),
                dial: "00101".to_string(),
            },
            BlfEntry {
                watch: "102".to_string(),
                dial: String::new(),
            },
        ];
        let cleaned = Draft::clean_entries(&entries);
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned[0].watch, "102");
    }

    #[tokio::test]
    async fn the_add_button_opens_the_form_and_brings_it_into_view() {
        // The user's report: the first account's headers and lamps fill
        // the page, there is no way to scroll, and there is no way to
        // fold the account away — so the form for another account is
        // out of reach.
        //
        // The **+ Add** button in the left panel has to bring the form
        // with it: it opens the form and the page scrolls to it.
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let handle = tokio::runtime::Handle::current();
        let (mut app, _bus) = build_app(handle);
        app.view = View::Account;

        // A short window: the form is below the fold.
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1100.0, 400.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw(ui));
        output.textures_delta.clear();

        // The form is folded away to begin with: its own **Add** button
        // is not on the page.
        assert!(
            button_at(&output, "Add").is_none(),
            "the form for another account was open before it was asked for"
        );

        // Press **+ Add** in the left panel.
        let add = button_at(&output, "+ Add").expect("the left panel has no add button");
        let pos = add.center();
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        input.events.push(egui::Event::PointerMoved(pos));
        input.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        input.events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
        let mut output = ctx.run_ui(input, |ui| app.draw(ui));
        output.textures_delta.clear();

        // The page scrolls to it, and the scroll is animated — so the
        // page needs a few frames to get there.
        let mut painted = false;
        for _ in 0..30 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw(ui));
            output.textures_delta.clear();
            if text_rect(&output, "Add another account").is_some() {
                painted = true;
                break;
            }
        }
        assert!(
            painted,
            "the + Add button did not bring the form for another account into view"
        );

        // And the form is open: its own **Add** button is there.
        let output = frame(&mut app, &ctx);
        assert!(
            button_at(&output, "Add").is_some(),
            "the form was not opened"
        );
    }

    #[tokio::test]
    async fn the_headers_and_the_lamps_can_be_folded_away() {
        // The user's report: the first account's headers and lamps
        // fill the page, and there is no way to fold them away to get
        // to the form for another account.
        //
        // They are folded away to begin with now — and they open again
        // when they are asked for.
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.accounts[0].custom_headers = vec![("X-var1".to_string(), "one".to_string())];
        app.accounts[0].blf_extensions = vec![qsoftphone_core::model::account::BlfEntry {
            watch: "105".to_string(),
            dial: String::new(),
        }];
        reload_the_editor(&mut app);
        app.view = View::Account;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            !text.contains("X-var1"),
            "the headers did not fold away:\n{text}"
        );
        assert!(
            !text.contains("The lamps in the left panel say"),
            "the lamps did not fold away:\n{text}"
        );

        // And they open again when they are asked for.
        open_block(&mut app, &ctx, "CUSTOM HEADERS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(text.contains("X-var1"), "the headers did not open:\n{text}");

        open_block(&mut app, &ctx, "WATCHED EXTENSIONS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("The lamps in the left panel say"),
            "the lamps did not open:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_account_editor_shows_the_accounts_own_headers() {
        // The extra headers the account puts on its calls are edited
        // with the account: they are per-account policy, and a policy
        // that lives on another page is a policy nobody edits.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].custom_headers = vec![
            ("X-var1".to_string(), "one".to_string()),
            ("X-var2".to_string(), "$called".to_string()),
        ];
        reload_the_editor(&mut app);
        app.view = View::Account;

        // The headers are a block of their own, folded away until they
        // are asked for.
        open_block(&mut app, &ctx, "CUSTOM HEADERS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("X-var1"),
            "the header is not on the account page:\n{text}"
        );
        assert!(
            text.contains("one"),
            "the header's value is not on the account page:\n{text}"
        );
        assert!(
            text.contains("X-var2"),
            "the second header is not on the account page:\n{text}"
        );
        assert!(
            text.contains("$called"),
            "the template is not shown as it was typed:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_account_editor_says_when_a_header_name_is_not_one() {
        // A name with a space in it would split the message in two.
        // The user is told while the account is open, not when the
        // next call goes out.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.accounts[0].custom_headers = vec![("X bad".to_string(), "one".to_string())];
        reload_the_editor(&mut app);
        app.view = View::Account;

        open_block(&mut app, &ctx, "CUSTOM HEADERS");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("is not a header name"),
            "the account page does not say why the header will not go out:\n{text}"
        );
    }

    #[test]
    fn the_headers_survive_the_round_trip_through_the_editor() {
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.custom_headers = vec![
            ("X-var1".to_string(), "one".to_string()),
            ("X-var2".to_string(), "$called".to_string()),
        ];

        let draft = Draft::from_account(&account);
        assert_eq!(draft.custom_headers.len(), 2);

        let saved = draft.to_account();
        assert_eq!(saved.custom_headers, account.custom_headers);
    }

    #[test]
    fn a_header_with_no_name_is_not_saved() {
        // The user typed a value and left the name blank, or cleared
        // the name. It is not a header, so it is not saved.
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.custom_headers = vec![
            ("".to_string(), "one".to_string()),
            ("X-var1".to_string(), "two".to_string()),
        ];

        let saved = Draft::from_account(&account).to_account();
        assert_eq!(saved.custom_headers.len(), 1);
        assert_eq!(saved.custom_headers[0].0, "X-var1");
    }

    #[test]
    fn a_header_with_a_name_and_no_value_is_saved() {
        // `X-Ticket:` with nothing after it is a header with an empty
        // value, and a PBX can want that.
        let mut account = Account::new("Office", "sip.example.com:5060", "104", "pw", "udp");
        account.custom_headers = vec![("X-Ticket".to_string(), String::new())];

        let saved = Draft::from_account(&account).to_account();
        assert_eq!(saved.custom_headers.len(), 1);
        assert_eq!(saved.custom_headers[0].0, "X-Ticket");
        assert_eq!(saved.custom_headers[0].1, "");
    }

    #[tokio::test]
    async fn an_incoming_call_opens_the_modal() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        assert!(app.incoming_call().is_none());
        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);

        let call = app.incoming_call().expect("the modal is not up");
        assert_eq!(call.peer, "6666");
        assert_eq!(call.caller_id, "Alice");
        assert_eq!(call.dialed_number, "6666");
    }

    #[tokio::test]
    async fn the_incoming_call_modal_cannot_be_dismissed() {
        // §5.7: the modal is not closable. No close button, no
        // click-outside-to-dismiss, no Esc — only Answer and Decline
        // end it.
        //
        // `egui::Modal` never closes itself: `should_close()` is an
        // opt-in the caller has to ask for, and this app never asks.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.incoming_call().is_some());

        // Esc, and a click outside the modal.
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        input.events.push(egui::Event::PointerButton {
            pos: egui::pos2(2.0, 2.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        frame_with(&mut app, &ctx, input);
        assert!(
            app.incoming_call().is_some(),
            "the modal must not be dismissable by the user"
        );
    }

    #[tokio::test]
    async fn answering_the_call_closes_the_modal() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.incoming_call().is_some());

        // The SIP layer reports the call as answered.
        let mut answered = CallEvent::new(CallEventType::CallAnswered);
        answered.call_id = "call-1".to_string();
        answered.call_direction = Some(Direction::Incoming);
        answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", answered);
        frame(&mut app, &ctx);

        assert!(app.incoming_call().is_none(), "the modal is still up");
    }

    #[tokio::test]
    async fn an_ended_call_closes_the_modal() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);
        assert!(app.incoming_call().is_some());

        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-1".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        ended.sip_code = 603;
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        assert!(app.incoming_call().is_none(), "the modal is still up");
    }

    #[tokio::test]
    async fn the_call_panel_follows_the_newest_call() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.call_id = "call-2".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "100".to_string();
        bus.publish("acct-ui-1", outgoing);
        frame(&mut app, &ctx);

        let call = app.active_call().expect("no call is shown");
        assert_eq!(call.call_id, "call-2");
        assert_eq!(call.peer, "100");
    }

    #[tokio::test]
    async fn a_call_from_an_unregistered_account_is_refused() {
        // The dialer is only live for a registered account, and the
        // call layer refuses it as well.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        app.dial_number = "100".to_string();
        app.place_call();

        assert!(
            app.status.contains("not registered"),
            "the app must say why: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_window_opens_on_the_call_page() {
        // The account settings are a page, not the front of the
        // window: a softphone is for calling.
        let (app, _bus) = build_app(tokio::runtime::Handle::current());
        assert_eq!(app.view, View::Call);
    }

    #[tokio::test]
    async fn an_incoming_call_switches_to_the_call_page() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The user is looking at the account settings.
        app.view = View::Account;

        bus.publish("acct-ui-1", incoming_event());
        frame(&mut app, &ctx);

        assert_eq!(app.view, View::Call, "the call page must come forward");
    }

    #[tokio::test]
    async fn the_calls_are_listed_in_the_order_they_arrived() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut first = CallEvent::new(CallEventType::OutgoingCallInitiated);
        first.call_id = "call-1".to_string();
        first.call_direction = Some(Direction::Outgoing);
        first.call_state = "initiating".to_string();
        first.callee = "111".to_string();

        let mut second = CallEvent::new(CallEventType::OutgoingCallInitiated);
        second.call_id = "call-2".to_string();
        second.call_direction = Some(Direction::Outgoing);
        second.call_state = "initiating".to_string();
        second.callee = "222".to_string();

        bus.publish("acct-ui-1", first);
        bus.publish("acct-ui-1", second);
        frame(&mut app, &ctx);

        let calls = app.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].call_id, "call-1");
        assert_eq!(calls[1].call_id, "call-2");
    }

    #[tokio::test]
    async fn the_newest_call_is_the_one_the_panel_shows() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut first = CallEvent::new(CallEventType::OutgoingCallInitiated);
        first.call_id = "call-1".to_string();
        first.call_direction = Some(Direction::Outgoing);
        first.call_state = "initiating".to_string();
        first.callee = "111".to_string();

        let mut second = CallEvent::new(CallEventType::OutgoingCallInitiated);
        second.call_id = "call-2".to_string();
        second.call_direction = Some(Direction::Outgoing);
        second.call_state = "initiating".to_string();
        second.callee = "222".to_string();

        bus.publish("acct-ui-1", first);
        bus.publish("acct-ui-1", second);
        frame(&mut app, &ctx);

        let active = app.active_call().expect("no call is shown");
        assert_eq!(active.call_id, "call-1", "the first call stays active");
    }

    // -- M3: the history --

    /// Publish a call that starts, is answered and ends.
    async fn run_a_call(bus: &CallBus, call_id: &str, answered: bool) {
        let mut incoming = incoming_event();
        incoming.call_id = call_id.to_string();
        bus.publish("acct-ui-1", incoming);

        if answered {
            let mut ok = CallEvent::new(CallEventType::CallAnswered);
            ok.call_id = call_id.to_string();
            ok.call_direction = Some(Direction::Incoming);
            ok.call_state = "connected".to_string();
            bus.publish("acct-ui-1", ok);
        }

        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = call_id.to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        ended.sip_code = if answered { 200 } else { 0 };
        ended.hangup_cause = "Normal".to_string();
        bus.publish("acct-ui-1", ended);
    }

    /// Wait for the history to answer, and drain it.
    async fn wait_for_history(app: &mut QSoftphoneApp, ctx: &egui::Context, wanted: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.history_rows.len() < wanted && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            frame(app, ctx);
        }
    }

    #[tokio::test]
    async fn a_finished_call_lands_in_the_history() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call(&bus, "call-1", true).await;
        frame(&mut app, &ctx);
        wait_for_history(&mut app, &ctx, 1).await;

        assert_eq!(app.history_rows.len(), 1, "the call was not stored");
        let row = &app.history_rows[0];
        // §5.3: the remote party is the caller, never our own
        // extension.
        assert_eq!(row.remote_number, "6666");
        assert_eq!(row.remote_uri, "sip:6666@sip.example.com");
        assert_eq!(row.direction, HistoryDirection::Incoming);
        assert!(row.answered);
        assert_eq!(row.sip_code, 200);
        assert_eq!(row.dialed_number, "6666");
    }

    #[tokio::test]
    async fn an_unanswered_incoming_call_is_stored_as_missed() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call(&bus, "call-1", false).await;
        frame(&mut app, &ctx);
        wait_for_history(&mut app, &ctx, 1).await;

        assert_eq!(app.history_rows.len(), 1, "the call was not stored");
        let row = &app.history_rows[0];
        assert_eq!(row.direction, HistoryDirection::Missed);
        assert!(!row.answered);
    }

    #[tokio::test]
    async fn the_messages_page_draws() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.view = View::Messages;
        let output = frame(&mut app, &ctx);
        assert!(!output.shapes.is_empty(), "the frame drew nothing");
    }

    #[tokio::test]
    async fn the_messages_page_shows_the_conversation() {
        // The conversations are on the left and the text of the open one
        // on the right: a conversation the user cannot read is a
        // conversation that is not there.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.message_conversations = vec![Conversation {
            peer: "6666".to_string(),
            peer_name: "Alice".to_string(),
            last_body: "are you there?".to_string(),
            last_at: 1_000,
            unread: 1,
        }];
        app.message_lines = vec![TextMessage::incoming(
            "acct-ui-1",
            "6666",
            "Alice",
            "are you there?",
            1_000,
        )];
        app.message_peer = Some("6666".to_string());
        app.view = View::Messages;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("Alice"),
            "the conversation is not on the screen:\n{text}"
        );
        assert!(
            text.contains("are you there?"),
            "the text of the message is not on the screen:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_unread_count_is_on_the_messages_tab() {
        // A message that came in while the user was on another page has
        // to say so where the user is looking.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.message_unread = 2;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Messages (2)"),
            "the unread count is not on the tab:\n{text}"
        );
    }

    #[tokio::test]
    async fn a_message_that_came_in_is_stored_and_counted() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.take_a_message(
            "acct-ui-1",
            "6666",
            "Alice",
            "hello there",
            MessageDirection::Incoming,
        );

        // The write happens on the runtime; the answer comes back on the
        // channel and is drained at the top of the frame (§3).
        let mut stored = false;
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            frame(&mut app, &ctx);
            if !app.message_conversations.is_empty() {
                stored = true;
                break;
            }
        }

        assert!(stored, "the message was not stored");
        assert_eq!(app.message_conversations[0].peer, "6666");
        assert_eq!(app.message_unread, 1, "a message nobody opened is unread");
        assert!(
            app.status.contains("A message came in from 6666"),
            "the status line must say it: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn a_message_that_did_not_go_out_says_so_and_keeps_the_text() {
        // The user has to know the message failed, and has to be able to
        // send it again: the text stays in the composer.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.message_text = "hello there".to_string();
        app.report_a_failed_message("6666", "the server answered 403");

        assert!(
            app.status.contains("did not go out"),
            "the status line must say the message failed: {}",
            app.status
        );
        assert!(
            app.status.contains("403"),
            "the status line must say why: {}",
            app.status
        );
        assert!(
            app.status.contains("6666"),
            "the status line must say to whom: {}",
            app.status
        );
        assert_eq!(
            app.message_text, "hello there",
            "a message that did not go out is not a message: the text has to stay"
        );
    }

    #[tokio::test]
    async fn a_message_that_went_out_empties_the_composer() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.message_text = "hello there".to_string();
        app.take_a_message(
            "acct-ui-1",
            "6666",
            "",
            "hello there",
            MessageDirection::Outgoing,
        );

        assert!(
            app.message_text.is_empty(),
            "the composer is emptied when the message goes out"
        );
        assert!(
            app.status.contains("is on its way"),
            "the status line must say it: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_panel_says_that_messages_are_waiting() {
        // The server says how many messages are waiting, and the panel
        // says so where the user is looking.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.take_the_waiting_messages("acct-ui-1", true, 3, 1);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("MESSAGES"),
            "the panel has no messages section:\n{text}"
        );
        assert!(
            text.contains("3 waiting"),
            "the panel does not say how many are waiting:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_messages_page_says_that_messages_are_waiting() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.take_the_waiting_messages("acct-ui-1", true, 3, 1);
        app.view = View::Messages;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("The server says 3 messages are waiting."),
            "the page does not say what is waiting:\n{text}"
        );
    }

    #[tokio::test]
    async fn a_server_that_says_nothing_is_waiting_takes_the_indicator_away() {
        // The `Messages-Waiting` header says *no*: whatever the count
        // was, the indicator goes away.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.take_the_waiting_messages("acct-ui-1", true, 3, 1);
        app.take_the_waiting_messages("acct-ui-1", false, 0, 0);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            !text.contains("waiting"),
            "the indicator is still there:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_header_without_a_count_does_not_erase_the_count() {
        // The `Messages-Waiting` header carries no count, so a header
        // that says *yes* must not throw the count of the subscription
        // away.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.take_the_waiting_messages("acct-ui-1", true, 3, 1);
        app.take_the_waiting_messages("acct-ui-1", true, 0, 0);

        let state = app
            .message_waiting
            .get("acct-ui-1")
            .expect("the account is waiting");
        assert_eq!(state.count, 3, "the count of the subscription is kept");
        assert!(state.waiting);
    }

    #[tokio::test]
    async fn the_history_page_draws() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.view = View::History;
        let output = frame(&mut app, &ctx);
        assert!(!output.shapes.is_empty(), "the frame drew nothing");
    }

    #[tokio::test]
    async fn the_history_row_offers_a_redial_without_being_expanded() {
        // The redial is what people come to the history for, so it is
        // in the row: making the user expand a row to find it is a step
        // too many.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let record = CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        );
        app.history_rows = vec![record.clone()];
        app.view = View::History;

        // The row is not expanded.
        assert!(app.history_expanded.is_none());

        let output = frame(&mut app, &ctx);
        let button = button_at(&output, "Redial").expect("the row has no redial");

        // Clicking it dials the number back.
        click_at(&mut app, &ctx, button);

        assert_eq!(app.dial_number, "6661", "the redial did not happen");
    }

    #[tokio::test]
    async fn the_history_is_a_table_with_a_header() {
        // The rows are read down the columns, and a row of marks with
        // nothing to say what the columns are is not a table.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.history_rows = vec![CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        )];
        app.view = View::History;
        let output = frame(&mut app, &ctx);

        let mut headers = Vec::new();
        for title in [
            "dir", "Number", "Account", "Duration", "Time", "code", "status",
        ] {
            let rect = text_at(&output, title)
                .unwrap_or_else(|| panic!("the table has no {title:?} column"));
            headers.push(rect);
        }

        // The header is a row: the columns are side by side, at the
        // same height, in the order they were asked for.
        let first = headers[0];
        for (index, rect) in headers.iter().enumerate().skip(1) {
            assert!(
                rect.min.y > first.min.y - 2.0 && rect.min.y < first.min.y + 2.0,
                "the {index} column is not on the header row"
            );
            assert!(
                rect.min.x > headers[index - 1].min.x,
                "the {index} column is to the left of the one before it"
            );
        }

        // And the row is under the header, in the column it belongs
        // to: the number is between "dir" and "Account", and below
        // the header.
        let number = text_at(&output, "6661").expect("the row has no number");
        assert!(
            number.min.y > first.max.y,
            "the row is not under the header: {number:?} against {first:?}"
        );
        assert!(
            number.min.x >= headers[1].min.x && number.max.x <= headers[2].min.x,
            "the number is not in the Number column: {number:?}"
        );
    }

    /// The history says which account the call was on.
    ///
    /// Two accounts of the same person are two accounts, and a call
    /// the user cannot place is a call they cannot account for.
    #[tokio::test]
    async fn the_history_says_which_account_the_call_was_on() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let mut record = CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        );
        record.id = 1;
        app.history_rows = vec![record];
        app.view = View::History;

        let output = frame(&mut app, &ctx);

        // The column is there, and it is next to the number.
        //
        // "Account" is on the page twice — the page switcher has one
        // and the table has one — so the column is the one that is on
        // the header row with the number.
        let number = text_at(&output, "Number").expect("the table has no Number column");
        let account = texts_at(&output, "Account")
            .into_iter()
            .find(|rect| (rect.min.y - number.min.y).abs() < 2.0)
            .expect("the table has no Account column");
        assert!(
            account.min.x > number.min.x,
            "the Account column is not after the Number column: {account:?} against {number:?}"
        );

        // And the row names the account in it.
        //
        // The name is in the accounts list too, so it is the **place**
        // that is checked: the cell has to be in the Account column,
        // and not in the panel on the left.
        let cells = texts_at(&output, "Office");
        assert!(
            cells.iter().any(|cell| {
                cell.min.x >= account.min.x - 2.0 && cell.max.x <= account.max.x + 2.0
            }),
            "the row does not name the account in the Account column: {cells:?} against {account:?}"
        );
    }

    /// A call of an account that is gone says so.
    ///
    /// The user removed the account, and the call is still in the
    /// history: a dash is the truth, and a name that is not there
    /// any more would not be.
    #[tokio::test]
    async fn a_call_of_an_account_that_is_gone_says_so() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let mut record = CallRecord::from_incoming(
            "acct-gone",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        );
        record.id = 1;
        app.history_rows = vec![record];
        app.history_expanded = Some(1);
        app.view = View::History;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Account: —"),
            "the details do not say that the account is gone:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_details_of_a_row_are_under_that_row() {
        // The bug the user reported: the row said "Hide", so it was
        // expanded, and the details were nowhere to be seen. They were
        // drawn under the **whole table**, and a history with twenty
        // calls put the details of the first row below the twentieth.
        //
        // The C++ expands the details inside the row
        // (`src/ui/HistoryPanel.qml`: an "Expanded details panel" that
        // fills the row's width), and so does this now: the details of
        // the first row are between the first row and the second.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let mut rows = Vec::new();
        for (index, number) in ["6661", "6662", "6663"].into_iter().enumerate() {
            let mut record = CallRecord::from_incoming(
                "acct-ui-1",
                format!("call-{number}"),
                format!("sip:{number}@sip.example.com"),
                number,
                "",
                1_000 + index as i64 * 1_000,
                2_000 + index as i64 * 1_000,
                200,
                "Normal",
                true,
            );
            record.id = index as i64 + 1;
            rows.push(record);
        }
        app.history_rows = rows;
        app.history_expanded = Some(1);
        app.view = View::History;

        let output = frame(&mut app, &ctx);

        let first = text_at(&output, "6661").expect("the first row has no number");
        let second = text_at(&output, "6662").expect("the second row has no number");
        let details =
            text_starting_at(&output, "Started: ").expect("the expanded row shows no details");

        assert!(
            details.min.y > first.min.y,
            "the details are not under their own row: {details:?} against {first:?}"
        );
        assert!(
            details.max.y < second.min.y,
            "the details are under the next row, not under their own: {details:?} against {second:?}"
        );
    }

    #[test]
    fn the_app_says_where_the_silence_is() {
        // "There is no sound" is not a diagnosis, and a call has three
        // places a silence can be. The numbers say which one it is.
        let quiet = media_status(0.0, 0.0, 0.0);
        assert!(
            silence_diagnosis(&quiet)
                .expect("a quiet call says something")
                .contains("peer is sending silence"),
            "the peer was silent and the app did not say so"
        );

        let blocked = media_status(0.18, 0.0, 0.02);
        assert!(
            silence_diagnosis(&blocked)
                .expect("a call says something")
                .contains("the speaker is getting silence"),
            "the audio never reached the speaker and the app did not say so"
        );

        let mute = media_status(0.18, 0.14, 0.0);
        assert!(
            silence_diagnosis(&mute)
                .expect("a call says something")
                .contains("peer hears nothing"),
            "the microphone picked up nothing and the app did not say so"
        );

        let muted = qsoftphone_media::MediaStatus {
            mic_muted: true,
            ..media_status(0.18, 0.14, 0.02)
        };
        assert!(
            silence_diagnosis(&muted)
                .expect("a call says something")
                .contains("muted"),
            "the microphone was muted and the app did not say so"
        );

        // A call in which everything works says nothing at all.
        let good = media_status(0.18, 0.14, 0.02);
        assert!(
            silence_diagnosis(&good).is_none(),
            "a working call complained: {:?}",
            silence_diagnosis(&good)
        );
    }

    #[test]
    fn a_level_is_read_in_decibels() {
        assert_eq!(level_text(0.0), "silent");
        assert_eq!(level_text(0.1836), "-15 dB");
        assert_eq!(level_text(1.0), "0 dB");
    }

    /// A media status with the levels the test cares about.
    fn media_status(incoming: f32, played: f32, outgoing: f32) -> qsoftphone_media::MediaStatus {
        media_status_live(incoming, incoming, played, outgoing)
    }

    /// A media status where the peer's loudest moment and the peer's
    /// level right now are not the same thing.
    ///
    /// That is the shape of a line that carried a beep in the first
    /// second and room noise ever since.
    fn media_status_live(
        incoming_peak: f32,
        incoming_level: f32,
        played: f32,
        outgoing: f32,
    ) -> qsoftphone_media::MediaStatus {
        qsoftphone_media::MediaStatus {
            codec: qsoftphone_media::Codec::G722,
            payload_type: 9,
            port: 4000,
            remote: Some("10.0.0.1:4000".to_string()),
            running: true,
            microphone: Some("Microphone".to_string()),
            speaker: Some("Speaker".to_string()),
            problem: None,
            mic_muted: false,
            speaker_muted: false,
            held: false,
            incoming_peak,
            incoming_level,
            outgoing_peak: outgoing,
            sent_peak: outgoing,
            microphone_gain: 1.0,
            speaker_gain: 1.0,
            played_peak: played,
            peer_lost: 0,
            peer_received: 0,
        }
    }

    #[tokio::test]
    async fn the_button_that_opens_the_details_is_on_the_page() {
        // The table is measured against the clip rectangle and not
        // against the available width: inside the scroll area the
        // available width runs past the edge of the window — the
        // panel's own margin is not clipped away — so a table sized
        // against it put the button that opens the details outside the
        // window, where it cannot be clicked.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.history_rows = vec![CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        )];
        app.view = View::History;

        // A narrow window — the size the user has.
        let width = 716.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(width, 924.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw(ui));
        output.textures_delta.clear();

        let details = button_at(&output, "Details").expect("the row has no details button");
        assert!(
            details.max.x <= width,
            "the details button is outside the window: {details:?}"
        );
    }

    #[tokio::test]
    async fn the_history_table_has_a_header_when_there_is_nothing_to_put_under_it() {
        // A table that only grows a header once it has rows is a list
        // that occasionally grows a header.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::History;
        let output = frame(&mut app, &ctx);

        for title in [
            "dir", "Number", "Account", "Duration", "Time", "code", "status",
        ] {
            assert!(
                text_at(&output, title).is_some(),
                "the empty table has no {title:?} column"
            );
        }
        let text = screen_text(&output);
        assert!(
            text.contains("No calls yet."),
            "the empty table does not say it is empty:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_history_says_when_the_call_started_and_when_it_ended() {
        // The bug the user reported: "Started" and "Ended" always read
        // the same. A call that lasted twenty seconds starts and ends
        // in the same minute, so the timestamps have to carry the
        // seconds — otherwise the history looks like it does not know
        // when the call ended.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let started = 1_000_000_000_000;
        let ended = started + 22_000;
        let mut record = CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:559@193.178.169.164:5161",
            "559",
            "",
            started,
            ended,
            200,
            "OK",
            true,
        );
        record.id = 1;
        app.history_rows = vec![record];
        app.history_expanded = Some(1);
        app.view = View::History;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        let start = text
            .lines()
            .find_map(|line| line.strip_prefix("Started: "))
            .unwrap_or_else(|| panic!("the details have no start:\n{text}"));
        let stop = text
            .lines()
            .find_map(|line| line.strip_prefix("Ended: "))
            .unwrap_or_else(|| panic!("the details have no end:\n{text}"));

        assert_ne!(start, stop, "the start and the end read the same: {start}");
        // And the seconds are in there — that is what tells them
        // apart.
        assert!(
            start.matches(':').count() == 2,
            "the timestamp has no seconds: {start}"
        );
    }

    #[tokio::test]
    async fn the_keypad_is_only_on_the_call_page() {
        // The C++ has one keypad, always on the dialer page. So is
        // this one.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Call;
        let output = frame(&mut app, &ctx);
        for digit in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "0", "#"] {
            assert!(
                button_at(&output, digit).is_some(),
                "the keypad has no {digit:?}"
            );
        }

        // And it is only on the call page.
        app.view = View::History;
        let output = frame(&mut app, &ctx);
        assert!(
            button_at(&output, "5").is_none(),
            "the keypad is on the history page as well"
        );
    }

    #[tokio::test]
    async fn the_keypad_dials_when_the_app_is_idle_and_sends_tones_in_a_call() {
        // The C++ has one keypad that does both jobs: "it dials
        // numbers when idle and sends DTMF tones during the call"
        // (`src/ui/Dialer.qml`). This is the same keypad.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        // Idle: the key dials the number.
        app.view = View::Call;
        let output = frame(&mut app, &ctx);
        let five = button_at(&output, "5").expect("the keypad has no 5");
        click_at(&mut app, &ctx, five);
        assert_eq!(app.dial_number, "5", "the key did not dial the number");

        // In a call: the same key sends a tone and does not touch the
        // number. The tone cannot be sent here — there is no stack
        // behind the test — but the branch is the one that matters,
        // and it says so.
        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-1".to_string();
        ok.call_direction = Some(Direction::Incoming);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let five = button_at(&output, "5").expect("the keypad has no 5");
        click_at(&mut app, &ctx, five);

        assert_eq!(
            app.dial_number, "5",
            "the key dialled the number during the call"
        );
        assert!(
            app.status.starts_with("Could not send the digit"),
            "the key did not send a tone during the call: {:?}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_panel_moves_to_the_call_that_is_up() {
        // "The user must click the call to have the active screen of
        // the call." — a call that has ended must not stay on the
        // panel: the user would be looking at a dead call while a live
        // one is up.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);
        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-1"),
            "the call that is up is not on the panel"
        );

        // The call ends.
        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-1".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        // A new call comes in.
        let mut incoming = incoming_event();
        incoming.call_id = "call-2".to_string();
        incoming.caller = "sip:7777@sip.example.com".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-2"),
            "the panel did not follow the call that is up"
        );
    }

    #[tokio::test]
    async fn the_panel_follows_the_call_that_was_answered() {
        // The call the user has just answered is the one they are
        // talking to. The panel follows it, and the keypad — which
        // sends its tones to the active call — with it.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // One call is up.
        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        // A second call comes in and is answered.
        let mut incoming = incoming_event();
        incoming.call_id = "call-2".to_string();
        incoming.caller = "sip:7777@sip.example.com".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-2".to_string();
        ok.call_direction = Some(Direction::Incoming);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-2"),
            "the panel did not follow the call that was answered"
        );
    }

    #[tokio::test]
    async fn the_panel_stays_on_the_call_the_user_picked() {
        // The user picked a call in the list: the panel stays on it,
        // even when another call is answered. The pick is theirs.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        // A second call, and it is **outgoing**: an incoming call that
        // is ringing puts the modal up, and the modal is modal.
        let mut second = CallEvent::new(CallEventType::OutgoingCallInitiated);
        second.call_id = "call-2".to_string();
        second.call_direction = Some(Direction::Outgoing);
        second.call_state = "initiating".to_string();
        second.callee = "sip:7777@sip.example.com".to_string();
        bus.publish("acct-ui-1", second);
        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-2".to_string();
        ok.call_direction = Some(Direction::Outgoing);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        // The panel follows the call that was answered.
        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-2"),
            "the panel did not follow the call that was answered"
        );

        // The user picks the first call in the list.
        let output = frame(&mut app, &ctx);
        let row = button_at(&output, "←  Alice").expect("the call list has no row for the call");
        click_at(&mut app, &ctx, row);
        frame(&mut app, &ctx);

        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-1"),
            "the panel did not go to the call the user picked"
        );
        assert!(app.active_pinned, "the pick did not stick");

        // Another call is answered: the panel stays where the user put
        // it.
        let mut third = CallEvent::new(CallEventType::OutgoingCallInitiated);
        third.call_id = "call-3".to_string();
        third.call_direction = Some(Direction::Outgoing);
        third.call_state = "initiating".to_string();
        third.callee = "sip:8888@sip.example.com".to_string();
        bus.publish("acct-ui-1", third);
        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-3".to_string();
        ok.call_direction = Some(Direction::Outgoing);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        assert_eq!(
            app.active_call().map(|call| call.call_id.as_str()),
            Some("call-1"),
            "the panel was taken away from the call the user picked"
        );
    }

    #[tokio::test]
    async fn the_keypad_sends_its_tones_to_the_call_that_is_up() {
        // The keypad sends to the active call. If the panel is on a
        // dead call, the digits dial a number instead of being sent as
        // tones — and the user hears nothing.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        // A call that comes in and ends.
        let mut incoming = incoming_event();
        incoming.call_id = "call-1".to_string();
        bus.publish("acct-ui-1", incoming);
        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-1".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);

        // A call that is up.
        let mut second = incoming_event();
        second.call_id = "call-2".to_string();
        second.caller = "sip:7777@sip.example.com".to_string();
        bus.publish("acct-ui-1", second);
        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-2".to_string();
        ok.call_direction = Some(Direction::Incoming);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        // The key sends a tone — to the call that is up, not to the
        // dead one.
        app.view = View::Call;
        let output = frame(&mut app, &ctx);
        let five = button_at(&output, "5").expect("the keypad has no 5");
        click_at(&mut app, &ctx, five);

        assert!(
            app.dial_number.is_empty(),
            "the key dialled the number during the call: {:?}",
            app.dial_number
        );
        assert!(
            app.status.contains("7777"),
            "the tone did not go to the call that is up: {:?}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_keypad_is_in_the_middle_of_the_call_page() {
        // "Why is it not in the middle of the window?" — it is now
        // between the number card and the calls, in the middle of the
        // page, as the C++ has it.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Call;
        let output = frame(&mut app, &ctx);

        let five = button_at(&output, "5").expect("the keypad has no 5");
        let number = text_at(&output, "Number").expect("the page has no number card");
        let calls = text_at(&output, "CALLS").expect("the page has no call list");

        // Between the number and the calls.
        assert!(
            five.min.y > number.max.y,
            "the keypad is above the number: {five:?} against {number:?}"
        );
        assert!(
            five.min.y < calls.min.y,
            "the keypad is below the calls: {five:?} against {calls:?}"
        );

        // And in the middle of the page, not in a corner.
        //
        // The call list starts at the left edge of the page's content,
        // so the middle of the content is halfway between it and the
        // right edge of the window.
        let content_left = calls.min.x;
        let content_middle = (content_left + 1100.0) / 2.0;
        assert!(
            (five.center().x - content_middle).abs() < 25.0,
            "the keypad is not in the middle: {five:?} against {content_middle}"
        );
    }

    #[tokio::test]
    async fn the_app_asks_to_be_drawn_again() {
        // egui only draws when something asks it to, and everything
        // that changes in this app arrives from outside egui: the
        // registration, the calls, the media, the history. Without
        // this the window sits on the last picture until the user
        // happens to move the mouse.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        frame(&mut app, &ctx);

        assert!(
            ctx.has_requested_repaint(),
            "the app does not ask to be drawn again: the window would sit on a stale picture"
        );
    }

    /// Publish a call that starts and is answered, and stays up.
    async fn run_a_call_that_stays_up(bus: &CallBus, call_id: &str) {
        let mut incoming = incoming_event();
        incoming.call_id = call_id.to_string();
        bus.publish("acct-ui-1", incoming);

        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = call_id.to_string();
        ok.call_direction = Some(Direction::Incoming);
        ok.call_state = "connected".to_string();
        bus.publish("acct-ui-1", ok);
    }

    #[tokio::test]
    async fn the_echo_test_will_not_run_during_a_call() {
        // The sound card is a shared resource: a second client on one
        // endpoint is what makes cpal report an overrun and the audio
        // break up.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.play_echo_test();

        assert!(
            matches!(app.echo_test, EchoTest::Failed(_)),
            "the echo test ran during a call: {:?}",
            app.echo_test
        );
    }

    #[tokio::test]
    async fn the_echo_test_works_again_after_the_call_is_over() {
        // The user's report: after a call with media, the echo test in
        // the settings stopped working — for the rest of the session.
        //
        // It was refused because a call was *selected*: the selection
        // is made when the call is placed and is never cleared. But a
        // call that is over has given the sound card back — the media
        // is released before the call-ended event is published, so the
        // card is free by the time the app knows the call is gone.
        //
        // The test that said otherwise used a call that had already
        // ended, so it asserted the bug and kept it alive.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // A call comes, is answered, and is over.
        run_a_call(&bus, "call-1", true).await;
        frame(&mut app, &ctx);

        assert!(
            !app.sound_card_is_busy(),
            "the sound card is still busy after the call ended"
        );

        // The devices are ones that are not there, so the test that
        // starts fails on its own, without touching the machine's
        // sound card.
        app.config.media.microphone = "no-such-microphone".to_string();
        app.config.media.speaker = "no-such-speaker".to_string();

        app.play_echo_test();

        assert!(
            matches!(app.echo_test, EchoTest::Running),
            "the echo test was still refused after the call ended: {:?}",
            app.echo_test
        );
    }

    #[tokio::test]
    async fn the_test_sound_waits_for_the_call_that_is_up() {
        // The same sound card and the same rule: a second client on
        // one endpoint is what makes the audio break up. The test sound
        // had no rule at all, so it played over a call.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.play_test_sound();

        assert!(
            matches!(app.sound_test, SoundTest::Failed(_)),
            "the test sound played during a call: {:?}",
            app.sound_test
        );
    }

    #[tokio::test]
    async fn the_echo_test_is_given_up_on_if_the_sound_card_does_not_answer() {
        // The test runs on its own thread, so a sound card that never
        // answers cannot freeze the window — but the button must not sit
        // at "Listening…" for ever.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.echo_test = EchoTest::Running;
        app.echo_started = Some(std::time::Instant::now());
        frame(&mut app, &ctx);
        assert!(
            matches!(app.echo_test, EchoTest::Running),
            "the echo test was given up on before its time was up"
        );

        app.echo_started =
            Some(std::time::Instant::now() - ECHO_DEADLINE - std::time::Duration::from_secs(1));
        frame(&mut app, &ctx);
        assert!(
            matches!(app.echo_test, EchoTest::Failed(_)),
            "the echo test is still listening after its deadline: {:?}",
            app.echo_test
        );
    }

    #[tokio::test]
    async fn the_echo_test_is_on_the_settings_page() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        let output = frame(&mut app, &ctx);

        assert!(
            button_at(&output, "Echo test").is_some(),
            "the settings page has no echo test"
        );
        let text = screen_text(&output);
        assert!(
            text.contains("microphone"),
            "the echo test does not say it plays the microphone:\n{text}"
        );
    }

    /// Scroll the settings page until the text is on the screen.
    ///
    /// The page is longer than the window, and a widget that is out of
    /// sight cannot be clicked: the click lands outside the window and
    /// nothing happens.
    fn scroll_to(app: &mut QSoftphoneApp, ctx: &egui::Context, text: &str) -> egui::Rect {
        for _ in 0..20 {
            let output = frame(app, ctx);
            if let Some(rect) = text_at(&output, text) {
                if rect.min.y > 0.0 && rect.max.y < 700.0 {
                    return rect;
                }
            }
            // The page is scrolled the way a user scrolls it: with the
            // wheel, over the page.
            let mut input = egui::RawInput::default();
            input
                .events
                .push(egui::Event::PointerMoved(egui::pos2(550.0, 500.0)));
            input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -150.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::default(),
            });
            let _ = frame_with(app, ctx, input);
        }
        panic!("the text {text} did not come into view");
    }

    /// The auto answer is a setting, and it is on the settings page.
    #[tokio::test]
    async fn the_auto_answer_is_on_the_settings_page() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        let output = frame(&mut app, &ctx);

        assert!(
            text_at(&output, "AUTO ANSWER").is_some(),
            "the settings page has no auto-answer section:\n{}",
            screen_text(&output)
        );
        assert!(
            text_at(&output, "Answer incoming calls by themselves").is_some(),
            "the settings page has no auto-answer switch:\n{}",
            screen_text(&output)
        );
    }

    /// The switch is the setting: it turns the auto answer on, and the
    /// call layer hears about it at once.
    ///
    /// The call layer holds a copy of the settings, and a copy that is
    /// not the one the user has just changed is a copy that answers the
    /// calls by the old rules.
    #[tokio::test]
    async fn the_auto_answer_switch_reaches_the_call_layer() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        // The switch is near the bottom of a page that is longer than
        // the window, so the page is scrolled to it first.
        let switch = scroll_to(&mut app, &ctx, "Answer incoming calls by themselves");

        click_at(&mut app, &ctx, switch);

        assert!(
            app.config.auto_answer.enabled,
            "the switch did not turn the auto answer on"
        );
        assert!(
            app.calls.auto_answer().enabled,
            "the call layer did not hear about the auto answer"
        );
    }

    /// The setting is written to the file.
    ///
    /// A switch that is forgotten when the app closes is a switch that
    /// is off again tomorrow morning.
    #[tokio::test]
    async fn the_auto_answer_setting_is_written_to_the_file() {
        let (mut app, _bus) =
            build_app_in_own_folder("auto-answer", tokio::runtime::Handle::current());

        app.set_auto_answer(AutoAnswerConfig {
            enabled: true,
            delay_sec: 3,
            header: "X-Auto-Answer".to_string(),
            header_value: String::new(),
        });

        let file = app.paths.config_file();
        assert!(file.exists(), "the settings file was not written");
        let text = std::fs::read_to_string(&file).expect("the file reads");
        assert!(
            text.contains("autoAnswer"),
            "the file has no auto-answer section:\n{text}"
        );
        assert!(
            text.contains("X-Auto-Answer"),
            "the file has no header:\n{text}"
        );
    }

    /// The settings the app starts with are the ones the call layer
    /// works by.
    ///
    /// A file that says the calls are answered and a call layer that
    /// does not answer them is a setting that does nothing.
    #[tokio::test]
    async fn the_auto_answer_of_the_settings_file_reaches_the_call_layer() {
        let (mut app, _bus) =
            build_app_in_own_folder("auto-answer-start", tokio::runtime::Handle::current());

        app.config.auto_answer.enabled = true;
        app.set_auto_answer(app.config.auto_answer.clone());

        assert!(
            app.calls.auto_answer().enabled,
            "the call layer does not answer the calls the settings file asks it to"
        );
    }

    #[test]
    fn a_gain_is_read_in_decibels() {
        // A gain on its own means nothing to a user. Decibels mean
        // something to everybody: 0 dB is no change at all.
        assert_eq!(gain_in_decibels(1.0), 0.0);
        assert_eq!(gain_in_decibels(0.0), MIN_DB);
        assert!((gain_in_decibels(0.5) - -6.02).abs() < 0.01);
        assert!((gain_in_decibels(2.0) - 6.02).abs() < 0.01);

        // And back the other way.
        assert!((gain_from_decibels(0.0) - 1.0).abs() < 0.0001);
        assert!((gain_from_decibels(-6.02) - 0.5).abs() < 0.01);
        assert!((gain_from_decibels(24.0) - 15.85).abs() < 0.1);
    }

    #[tokio::test]
    async fn the_volume_knobs_are_on_the_settings_page() {
        // The settings hold the volume every call starts with.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.config.audio.microphone_volume = 4.0;
        app.config.audio.speaker_volume = 0.5;
        app.view = View::Settings;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("VOLUME"),
            "the settings page has no volume section:\n{text}"
        );
        assert!(
            text.contains("+12 dB"),
            "the microphone knob does not say where it is:\n{text}"
        );
        assert!(
            text.contains("-6 dB"),
            "the speaker knob does not say where it is:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_volume_knobs_are_on_the_call_page() {
        // The C++ has an in-call volume slider, and this is where it
        // belongs: the moment you want to turn it up is while you are
        // talking.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.config.audio.microphone_volume = 4.0;
        app.config.audio.speaker_volume = 0.5;

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);
        app.active_call_id = Some("call-1".to_string());
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("+12 dB"),
            "the call page has no microphone knob:\n{text}"
        );
        assert!(
            text.contains("-6 dB"),
            "the call page has no speaker knob:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_volume_knob_moves_the_config() {
        // The knob in the settings is the volume the next call starts
        // with, and it is written to the file.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        app.config.audio.microphone_volume = 1.0;
        app.set_default_volume(Some(4.0), None);

        assert!(
            (app.config.audio.microphone_volume - 4.0).abs() < 0.0001,
            "the volume was not taken: {}",
            app.config.audio.microphone_volume
        );
        // And the call layer was told, so the next call starts there.
        let media = app.calls.media_config();
        assert!(
            (media.microphone_gain - 4.0).abs() < 0.0001,
            "the call layer was not told: {}",
            media.microphone_gain
        );
    }

    #[test]
    fn the_echo_report_says_what_it_heard() {
        let nothing = qsoftphone_media::EchoReport {
            peak: 0.0,
            samples: 0,
            microphone: "Mic".to_string(),
            speaker: "Speaker".to_string(),
        };
        assert!(
            echo_report_text(&nothing).contains("nothing"),
            "a microphone that sent nothing does not say so"
        );

        let silent = qsoftphone_media::EchoReport {
            peak: 0.0,
            samples: 4_800,
            microphone: "Mic".to_string(),
            speaker: "Speaker".to_string(),
        };
        assert!(
            echo_report_text(&silent).contains("silent"),
            "a silent microphone does not say so"
        );

        let voice = qsoftphone_media::EchoReport {
            peak: 0.5,
            samples: 4_800,
            microphone: "Mic".to_string(),
            speaker: "Speaker".to_string(),
        };
        assert!(
            echo_report_text(&voice).contains("came in"),
            "a microphone that heard something does not say so"
        );
    }

    #[test]
    fn the_echo_report_says_which_devices_it_used() {
        // A quiet echo test is usually a device the user did not mean
        // to use: a laptop whose default speaker is "Headphone" while
        // the headphones are unplugged plays into nothing at all.
        let report = qsoftphone_media::EchoReport {
            peak: 0.5,
            samples: 4_800,
            microphone: "Microphone Array".to_string(),
            speaker: "Headphone".to_string(),
        };
        let text = echo_report_text(&report);
        assert!(
            text.contains("Microphone Array") && text.contains("Headphone"),
            "the echo report does not say which devices it used:\n{text}"
        );
    }

    #[test]
    fn the_echo_report_says_the_level_in_decibels() {
        // "The microphone was silent" and "the microphone heard a
        // whisper at -58 dB" are the same word and completely different
        // problems. Only the number tells them apart.
        let quiet = qsoftphone_media::EchoReport {
            peak: 0.000_465,
            samples: 240_128,
            microphone: "Microphone Array".to_string(),
            speaker: "Speaker".to_string(),
        };
        let text = echo_report_text(&quiet);
        assert!(
            text.contains("-67 dB"),
            "the report does not say how quiet the microphone was:\n{text}"
        );
        assert!(
            text.contains("heard nothing"),
            "the report does not say that nothing was heard:\n{text}"
        );

        let voice = qsoftphone_media::EchoReport {
            peak: 0.125,
            samples: 240_128,
            microphone: "Microphone Array".to_string(),
            speaker: "Speaker".to_string(),
        };
        let text = echo_report_text(&voice);
        assert!(
            text.contains("-18 dB") && text.contains("came in"),
            "the report does not say what it heard:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_echo_test_says_when_the_speaker_is_a_headphone() {
        // A headphone jack with nothing plugged into it is the
        // commonest reason a test is silent.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        app.echo_test = EchoTest::Done {
            text: "Your voice came in; the loudest moment was -18 dB.".to_string(),
            speaker: "Headphone (Realtek(R) Audio)".to_string(),
        };
        let output = frame(&mut app, &ctx);

        let text = screen_text(&output);
        assert!(
            text.contains("Headphone") && text.contains("plugged into it"),
            "the echo test does not warn about a headphone speaker:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_level_meter_is_there_while_the_echo_test_runs() {
        // The meter is the answer to "the microphone does not work":
        // if the user speaks and the bar does not move, the microphone
        // is not working.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        app.echo_test = EchoTest::Running;

        // The settings page is longer than the window, so the page is
        // scrolled the way a user scrolls it: with the wheel, over the
        // page. How far that is depends on what the page holds — every
        // setting makes it longer — so the scroll stops as soon as the
        // echo test is in sight, the way a user stops.
        let mut text = screen_text(&frame(&mut app, &ctx));
        for _ in 0..40 {
            if text.contains("Speak now") {
                break;
            }
            let mut input = egui::RawInput::default();
            input
                .events
                .push(egui::Event::PointerMoved(egui::pos2(550.0, 500.0)));
            input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -150.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::default(),
            });
            let _ = frame_with(&mut app, &ctx, input);
            text = screen_text(&frame(&mut app, &ctx));
        }

        assert!(
            text.contains("Speak now"),
            "the echo test does not ask the user to speak:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_call_list_holds_only_the_calls_that_are_up() {
        // A finished call belongs to the history, and the history has
        // its own page.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        // A call that is up: it is in the list.
        let mut incoming = incoming_event();
        incoming.call_id = "call-1".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        assert!(
            screen_text(&output).contains("6666"),
            "the call that is up is not in the call list"
        );

        // It is hung up: it leaves the list.
        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-1".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        ended.hangup_cause = "Normal".to_string();
        bus.publish("acct-ui-1", ended);
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);

        let text = screen_text(&output);
        assert!(
            text.contains("No calls up."),
            "the call list still holds a call that was hung up:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_milestone_note_is_gone() {
        // "M5 — settings" is the build's own bookkeeping. It says
        // nothing to a user.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        for view in [
            View::Call,
            View::History,
            View::Messages,
            View::Account,
            View::Settings,
        ] {
            app.view = view;
            let output = frame(&mut app, &ctx);
            let text = screen_text(&output);
            assert!(
                !text.contains("M5 — settings"),
                "the milestone note is back on the {view:?} page:\n{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_hung_up_call_leaves_the_status_ready() {
        // The status line used to stay on "Hanging up…" for ever,
        // because nothing ever said the call was over.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.status = "Hanging up…".to_string();

        run_a_call(&bus, "call-1", true).await;
        frame(&mut app, &ctx);

        assert_eq!(
            app.status, "Ready.",
            "the status line still says {:?}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_history_page_says_what_the_marks_mean() {
        // The rows use an arrow, a colour and a bare number, and none
        // of those explain themselves. The legend is the key.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::History;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        for expected in [
            "outgoing",
            "incoming",
            "a bare number is the SIP status code",
            // The result labels, so the colours have a key.
            "Missed",
            "Busy",
            "No answer",
            "Rejected",
            "Failed",
        ] {
            assert!(
                text.contains(expected),
                "the legend does not say {expected:?}:\n{text}"
            );
        }
    }

    #[tokio::test]
    async fn the_history_loads_the_rows_that_were_already_there() {
        // The window opens on a database that already has calls in it
        // — from yesterday, or from before the app was closed.
        let db = Db::open_in_memory().expect("db");
        let store = HistoryStore::new(&db);
        store
            .record(&CallRecord::from_outgoing(
                "acct-ui-1",
                "call-old",
                "sip:6666@sip.example.com",
                "Alice",
                1_000,
                61_000,
                200,
                "Normal",
                true,
            ))
            .expect("the row was stored");

        let (mut app, _bus) = build_app_with(db, tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        wait_for_history(&mut app, &ctx, 1).await;

        assert_eq!(app.history_rows.len(), 1, "the old call is not there");
        assert_eq!(app.history_rows[0].remote_number, "6666");
        assert_eq!(app.history_rows[0].remote_name, "Alice");
    }

    #[tokio::test]
    async fn a_redial_uses_the_dialled_number() {
        // §5.1: for an outgoing call the redial dials the number that
        // was dialled — for a DID-forwarded call the remote party is
        // the PBX that forwarded it.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let mut record = CallRecord::from_outgoing(
            "acct-ui-1",
            "call-did",
            "sip:asterisk@sip.example.com",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        );
        record.remote_number = "asterisk".to_string();
        record.dialed_number = "6666".to_string();

        app.redial(&record);

        // The account is not registered, so the call cannot be placed
        // — but the target is the dialled number, not the PBX.
        assert_eq!(app.dial_number, "6666");
    }

    #[tokio::test]
    async fn a_redial_of_an_incoming_call_calls_the_caller_back() {
        // The bug the user reported: a call from 6661 to 104 has a
        // dialled number of 104 — our own extension — and the redial
        // called us instead of the caller.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let record = CallRecord::from_incoming(
            "acct-ui-1",
            "call-in",
            "sip:6661@sip.example.com",
            "104",
            "",
            1_000,
            2_000,
            200,
            "Normal",
            true,
        );
        assert_eq!(record.remote_number, "6661");

        app.redial(&record);

        assert_eq!(app.dial_number, "6661");
    }

    #[tokio::test]
    async fn the_test_sound_is_played_off_the_interface_thread() {
        // The button opens the speaker and waits for the tone, so it
        // cannot run on the interface thread (§3). The work happens on
        // the runtime and the answer comes back on a channel.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        app.view = View::Settings;

        app.play_test_sound();
        assert_eq!(app.sound_test, SoundTest::Playing);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.sound_test == SoundTest::Playing && std::time::Instant::now() < deadline {
            frame(&mut app, &ctx);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // The tone was played, or the machine has no speaker to play
        // it on — both are answers, and neither is a hang.
        assert_ne!(
            app.sound_test,
            SoundTest::Playing,
            "the test sound never finished"
        );
    }

    /// The text on the screen.
    ///
    /// The shapes carry the text that was laid out, so this is what
    /// the user can read.
    fn screen_text(output: &egui::FullOutput) -> String {
        let mut text = String::new();
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                text.push_str(&text_shape.galley.job.text);
                text.push('\n');
            }
        }
        text
    }

    /// Where a piece of text is painted, left and right.
    ///
    /// Two pieces of text on top of each other are two unreadable
    /// pieces of text, so this is how they are caught.
    fn text_box(output: &egui::FullOutput, text: &str) -> Option<(f32, f32)> {
        for clipped in &output.shapes {
            if let egui::epaint::Shape::Text(text_shape) = &clipped.shape {
                if text_shape.galley.job.text == text {
                    let left = text_shape.pos.x;
                    let right = left + text_shape.galley.rect.width();
                    return Some((left, right));
                }
            }
        }
        None
    }

    #[tokio::test]
    async fn the_call_page_offers_no_codec_picker() {
        // M5: the codec picker is off the call page. It was in the
        // middle of the dialer, and a call page is no place for a
        // list of three codecs.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(!text.contains("Codec"), "the codec picker is back:\n{text}");
    }

    #[tokio::test]
    async fn the_whole_call_page_fits_the_window() {
        // The dialer and the calls list all have to be on the screen
        // at the size the app opens at. A row that is culled is a
        // button the user cannot press.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(text.contains("Number"), "the dialer is cut off:\n{text}");
        assert!(text.contains("Call"), "the call button is cut off:\n{text}");
        assert!(text.contains("CALLS"), "the call list is cut off:\n{text}");
        // The codec picker is not on the call page any more: it is in
        // the settings, where the rest of the media lives.
        assert!(
            !text.contains("Codec"),
            "the codec picker is back on the call page:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_settings_page_holds_the_codecs_and_the_sound_card() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        app.view = View::Settings;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(text.contains("CODECS"), "the codecs are cut off:\n{text}");
        assert!(text.contains("PCMU"), "the codecs are cut off:\n{text}");
        assert!(text.contains("G722"), "the codecs are cut off:\n{text}");
        assert!(
            text.contains("SOUND CARD"),
            "the sound card is cut off:\n{text}"
        );
        assert!(
            text.contains("Microphone"),
            "the microphone picker is cut off:\n{text}"
        );
        assert!(
            text.contains("Speaker"),
            "the speaker picker is cut off:\n{text}"
        );
        assert!(
            text.contains("Test sound"),
            "the test sound is cut off:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_settings_page_says_when_the_session_is_remote() {
        // A remote session brings the playback and not the microphone,
        // and the switch for the microphone is on the **client**. The
        // user has to be told where to look, or the call is one-way
        // for a reason nobody can guess.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        app.view = View::Settings;

        // Not a remote session: nothing to say.
        app.remote_session = false;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            !text.contains("remote session"),
            "a console session is being warned about:\n{text}"
        );

        // A remote session: the notice, and where to look.
        app.remote_session = true;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("remote session"),
            "the remote session is not on the page:\n{text}"
        );
        assert!(
            text.contains("Record from this computer"),
            "the notice does not say where to look:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_codecs_can_be_reordered_removed_and_added() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        assert_eq!(
            app.config.media.codecs,
            vec!["PCMU", "PCMA", "G722", "opus"],
            "the wideband codec is there by default"
        );

        // G.722 to the front — that is what a user with a PBX that
        // allows G.722 wants.
        app.move_codec(Codec::G722, true);
        app.move_codec(Codec::G722, true);
        assert_eq!(
            app.config.media.codecs,
            vec!["G722", "PCMU", "PCMA", "opus"]
        );

        // And the call layer was told, because the registrar and the
        // call layer share the settings.
        let media = app.calls.media_config();
        assert_eq!(
            media.codecs,
            vec![Codec::G722, Codec::Pcmu, Codec::Pcma, Codec::Opus]
        );

        // Out it goes, and back in again.
        app.remove_codec(Codec::G722);
        assert_eq!(app.config.media.codecs, vec!["PCMU", "PCMA", "opus"]);
        assert!(!app.enabled_codecs().contains(&Codec::G722));

        app.add_codec(Codec::G722);
        assert_eq!(
            app.config.media.codecs,
            vec!["PCMU", "PCMA", "opus", "G722"]
        );
    }

    #[tokio::test]
    async fn the_last_codec_cannot_be_turned_off() {
        // A call with no codec has no media at all.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        app.remove_codec(Codec::Pcmu);
        app.remove_codec(Codec::Pcma);
        app.remove_codec(Codec::G722);
        assert!(
            !app.config.media.codecs.is_empty(),
            "a codec has to stay on"
        );
    }

    #[tokio::test]
    async fn a_connected_call_says_what_the_media_is_doing() {
        // M4: the call page says what the media is doing, and offers
        // the two mute buttons.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut event = CallEvent::new(CallEventType::CallAnswered);
        event.user = "104".to_string();
        event.call_id = "call-media".to_string();
        event.call_direction = Some(Direction::Outgoing);
        event.call_state = "connected".to_string();
        event.callee = "sip:6666@sip.example.com".to_string();
        bus.publish("acct-ui-1", event);
        frame(&mut app, &ctx);

        app.active_call_id = Some("call-media".to_string());
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(text.contains("Media:"), "no media line:\n{text}");
        assert!(text.contains("Mute mic"), "no microphone button:\n{text}");
        assert!(text.contains("Mute speaker"), "no speaker button:\n{text}");
    }

    /// Run one frame of the UI in a window tall enough for the whole
    /// settings page.
    ///
    /// The settings page scrolls, and a widget that is scrolled out of
    /// sight is not painted — so a test that wants to see the bottom of
    /// the page needs a window that is tall enough to hold it.
    fn tall_frame(app: &mut QSoftphoneApp, ctx: &egui::Context) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1100.0, 3000.0),
            )),
            ..Default::default()
        };
        frame_with(app, ctx, input)
    }

    /// The video is on the settings page: the switch, the camera and the
    /// codec.
    ///
    /// The picture is a second stream beside the audio, and everything
    /// about it is global, the way the sound settings are: the camera
    /// is a device of the machine, not of an account.
    #[tokio::test]
    async fn the_settings_page_holds_the_video_codecs_and_the_camera() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        app.view = View::Settings;
        let output = tall_frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(text.contains("VIDEO"), "the video is cut off:\n{text}");
        assert!(
            text.contains("Send the picture"),
            "the picture switch is cut off:\n{text}"
        );
        assert!(
            text.contains("Camera"),
            "the camera picker is cut off:\n{text}"
        );
        assert!(text.contains("H264"), "the video codec is cut off:\n{text}");
    }

    /// The video settings reach the call layer and the settings file.
    ///
    /// The call layer keeps a copy of the settings, and a copy that is
    /// not the one the user has just changed is a copy that offers the
    /// old picture.
    #[tokio::test]
    async fn the_video_settings_are_saved_and_reach_the_call_layer() {
        let (mut app, _bus) = build_app_in_own_folder("video", tokio::runtime::Handle::current());

        app.set_video_enabled(true);
        app.set_video_source("HP TrueVision HD Camera".to_string());

        assert!(app.config.video.enabled, "the picture was not turned on");
        assert_eq!(
            app.config.video.source, "HP TrueVision HD Camera",
            "the camera was not chosen"
        );

        let video = app.calls.video_config();
        assert!(
            video.enabled,
            "the call layer was not told about the picture"
        );
        assert_eq!(
            video.source.as_deref(),
            Some("HP TrueVision HD Camera"),
            "the call layer still has the old camera"
        );

        // And the settings file has it: a switch that is only in the
        // memory is a switch that is off again tomorrow.
        let saved =
            AppConfig::load(&app.paths.config_file()).expect("the settings file was written");
        assert!(saved.video.enabled, "the picture was not saved");
        assert_eq!(saved.video.source, "HP TrueVision HD Camera");
    }

    #[tokio::test]
    async fn the_last_video_codec_cannot_be_turned_off() {
        // A call with no video codec has no picture in it.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        app.remove_video_codec(qsoftphone_media::VideoCodec::H264);
        assert!(
            !app.enabled_video_codecs().is_empty(),
            "a video codec has to stay on"
        );
    }

    /// The picture reaches the screen.
    ///
    /// The frame comes off the video stream as an I420 picture, is
    /// turned into RGBA, and is put into a texture. The texture is kept
    /// between the frames: a new one every frame would make the
    /// graphics card upload a picture that has not changed.
    #[tokio::test]
    async fn the_picture_reaches_the_screen() {
        let ctx = egui::Context::default();
        let mut texture: Option<egui::TextureHandle> = None;
        let frame = qsoftphone_media::VideoFrame::new(64, 48);

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            draw_video_panel(ui, None, Some(&frame), &mut texture);
        });
        output.textures_delta.clear();
        let first = texture.clone();
        assert!(first.is_some(), "the picture did not reach the screen");

        // The same picture, the same texture.
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            draw_video_panel(ui, None, Some(&frame), &mut texture);
        });
        output.textures_delta.clear();
        assert!(
            first == texture,
            "the texture was made again for the same picture"
        );
    }

    // The meter and the label that follows it: a regression test for a
    // number that was painted over the next thing.
    #[tokio::test]
    async fn the_meters_number_does_not_land_on_the_next_thing() {
        // The meter painted its number outside the space the layout had
        // given it, so the number landed on top of the text that came
        // after it: two pieces of text on top of each other, and
        // neither of them readable.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1100.0, 700.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.horizontal(|ui| {
                    draw_level_meter(ui, 0.18, 0.2, 140.0, true);
                    ui.label("after the meter");
                });
            });
        });
        output.textures_delta.clear();

        let number = text_box(&output, "-15 dB").expect("the meter has no number");
        let after = text_box(&output, "after the meter").expect("the label is gone");
        assert!(
            number.1 <= after.0,
            "the meter's number is painted over the next thing: {number:?} and {after:?}"
        );
    }

    #[tokio::test]
    async fn a_call_that_is_on_hold_says_so_and_offers_the_resume() {
        // The hold is the notification: the row says it, it blinks, and
        // it says how to get the call back.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let mut event = CallEvent::new(CallEventType::CallOnHold);
        event.user = "104".to_string();
        event.call_id = "call-hold".to_string();
        event.call_direction = Some(Direction::Outgoing);
        event.call_state = "onhold".to_string();
        event.callee = "sip:6666@sip.example.com".to_string();
        bus.publish("acct-ui-1", event);
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("on hold"),
            "the call on hold does not say it:\n{text}"
        );
        assert!(
            button_at(&output, "Resume").is_some(),
            "the call on hold has no way back:\n{text}"
        );
        assert!(
            button_at(&output, "Hold").is_none(),
            "the call on hold offers a second hold:\n{text}"
        );

        // And the window is drawn often enough for the blink to move.
        assert_eq!(
            app.repaint_interval(),
            HOLD_POLL,
            "the blink of a held call would not move"
        );
    }

    #[tokio::test]
    async fn answering_a_call_puts_the_other_one_on_hold() {
        // Two calls on one line: the one the user answers is the one
        // they are talking to, and the other goes on hold.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The call that is up: Alice.
        let mut outgoing = CallEvent::new(CallEventType::OutgoingCallInitiated);
        outgoing.user = "104".to_string();
        outgoing.call_id = "call-alice".to_string();
        outgoing.call_direction = Some(Direction::Outgoing);
        outgoing.call_state = "initiating".to_string();
        outgoing.callee = "sip:alice@example.com".to_string();
        bus.publish("acct-ui-1", outgoing);
        let mut answered = CallEvent::new(CallEventType::CallAnswered);
        answered.user = "104".to_string();
        answered.call_id = "call-alice".to_string();
        answered.call_direction = Some(Direction::Outgoing);
        answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", answered);

        // The call that is ringing: Bob.
        let mut incoming = CallEvent::new(CallEventType::IncomingCall);
        incoming.user = "104".to_string();
        incoming.call_id = "call-bob".to_string();
        incoming.call_direction = Some(Direction::Incoming);
        incoming.call_state = "ringing".to_string();
        incoming.caller = "sip:bob@example.com".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        // Alice is up and Bob is ringing: nothing is on hold yet. The
        // call the user is talking to is the one that is up, and the
        // other one is still waiting to be answered.
        assert!(
            !app.call_views["call-alice"].hold_requested,
            "a call that is up must not be on hold while the other one rings"
        );

        // The user answers Bob, and the peer says so: the call is up.
        let mut bob_answered = CallEvent::new(CallEventType::CallAnswered);
        bob_answered.user = "104".to_string();
        bob_answered.call_id = "call-bob".to_string();
        bob_answered.call_direction = Some(Direction::Incoming);
        bob_answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", bob_answered);
        frame(&mut app, &ctx);

        // The other line — Alice — is the one that goes on hold.
        assert!(
            app.call_views["call-alice"].hold_requested,
            "the other call was not put on hold"
        );
        assert!(
            !app.call_views["call-bob"].hold_requested,
            "the call that was answered was put on hold"
        );
    }

    #[test]
    fn the_other_line_is_the_call_that_is_up() {
        // The rule, on its own: the other line is the call of the
        // same account that is up and is not the one the user took.
        let mut call = CallView {
            account_id: "acct-1".to_string(),
            call_id: "call-1".to_string(),
            peer: "alice".to_string(),
            state: "connected".to_string(),
            ..Default::default()
        };
        let calls = vec![call.clone()];

        assert_eq!(
            the_other_call(&calls, "acct-1", "call-2").map(|found| found.call_id),
            Some("call-1".to_string()),
            "the call that is up is the other line"
        );
        assert!(
            the_other_call(&calls, "acct-1", "call-1").is_none(),
            "the call the user took is not the other line"
        );
        assert!(
            the_other_call(&calls, "acct-2", "call-2").is_none(),
            "a call of another account is not the other line"
        );

        // A call that is over is not it either.
        call.ended = true;
        let calls = vec![call];
        assert!(
            the_other_call(&calls, "acct-1", "call-2").is_none(),
            "a call that is over is not the other line"
        );
    }

    #[test]
    fn the_blink_alternates() {
        // The blink is the notification, and a notification that does
        // not alternate is a colour that never changes.
        assert!(blink_now(0.0), "the blink starts on");
        assert!(
            !blink_now(0.4),
            "the blink is off in the middle of the cycle"
        );
        assert!(blink_now(0.7), "the blink is on again");
    }

    #[test]
    fn a_path_that_drops_the_audio_says_so() {
        // The user's line: the echo comes back, but broken. The frames
        // the peer sent are not all there, and that is the fact that
        // explains it — and with G.722 it is worse than a dropout.
        let mut status = media_status(0.2, 0.2, 0.2);
        status.peer_lost = 216;
        status.peer_received = 574;
        let said = silence_diagnosis(&status).expect("a broken call says something");
        assert!(
            said.contains("dropping the audio"),
            "the path was dropping the audio and the app did not say so: {said}"
        );
        assert!(
            said.contains("G.722"),
            "the stateful codec was not mentioned: {said}"
        );

        // A call where the path carries everything says nothing about
        // it.
        let mut good = media_status(0.2, 0.2, 0.2);
        good.peer_lost = 1;
        good.peer_received = 574;
        assert!(
            silence_diagnosis(&good).is_none(),
            "a call with one lost frame complained: {:?}",
            silence_diagnosis(&good)
        );
    }

    #[test]
    fn a_call_that_is_too_quiet_says_so() {
        // "No sound" is not always silence: a line can carry room
        // noise and nothing else, and the user hears nothing for that
        // reason.
        let quiet = media_status(0.004, 0.004, 0.02);
        let said = silence_diagnosis(&quiet).expect("a quiet call says something");
        assert!(
            said.contains("too quiet to hear"),
            "the line was quiet and the app did not say so: {said}"
        );

        // The same for the other two directions.
        let quiet_out = media_status(0.2, 0.2, 0.004);
        let said = silence_diagnosis(&quiet_out).expect("a quiet call says something");
        assert!(
            said.contains("picking up almost nothing"),
            "the microphone was quiet and the app did not say so: {said}"
        );
    }

    #[test]
    fn a_line_that_carried_a_beep_and_then_went_quiet_is_called_quiet() {
        // The user's line: a burst in the first second and then almost
        // nothing. The peak says the peer was loud, the level says
        // there is nothing to hear — and the level is the one the
        // ear is given.
        let beeped = media_status_live(0.23, 0.002, 0.18, 0.012);
        let said = silence_diagnosis(&beeped).expect("a quiet call says something");
        assert!(
            said.contains("too quiet to hear"),
            "the line went quiet and the app did not say so: {said}"
        );

        // And a line that is loud right now is not complained about.
        let talking = media_status_live(0.23, 0.2, 0.18, 0.012);
        assert!(
            silence_diagnosis(&talking).is_none(),
            "a call with a voice on it was complained about: {:?}",
            silence_diagnosis(&talking)
        );
    }

    /// The transfer's progress, as the SIP layer would report it.
    fn transfer_event(
        call_id: &str,
        progress: TransferProgress,
        code: i32,
        reason: &str,
    ) -> CallEvent {
        let mut event = CallEvent::new(CallEventType::TransferProgress);
        event.call_id = call_id.to_string();
        event.call_direction = Some(Direction::Incoming);
        event.transfer_progress = Some(progress);
        event.transfer_code = code;
        event.transfer_reason = reason.to_string();
        event
    }

    #[test]
    fn the_transfer_banner_is_the_cxxs_wording() {
        // The C++'s `CallController::onTransferStatus`, word for word.
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Trying), 100, ""),
            "Transferring… new target trying"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Ringing), 180, ""),
            "Transferring… new target ringing"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Ringing), 183, ""),
            "Transferring… new target ringing"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Answered), 200, ""),
            "Transferring… new target answered"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Failed), 503, "unavailable"),
            "Transfer failed: 503 (unavailable)"
        );

        // A code this build does not know is still a transfer in
        // flight — saying "failed" about it would be a lie.
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Trying), 202, ""),
            "Transferring…"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Trying), 0, ""),
            "Transferring…"
        );

        // A transfer that ended without ever being answered says the
        // C++'s "no route to target".
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Failed), 0, "noresource"),
            "Transfer failed: no route to target"
        );
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Failed), 100, "noresource"),
            "Transfer failed: no route to target"
        );
    }

    #[test]
    fn the_banner_does_not_blame_noresource_for_a_transfer_that_worked() {
        // `terminated;reason=noresource` is on the final NOTIFY of a
        // **successful** transfer (RFC 3515 §2.4.7), so it must not
        // turn a working transfer into a failure.
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Answered), 200, "noresource"),
            "Transferring… new target answered"
        );

        // And a failure that carries it does not say "noresource" —
        // the code says what happened, and "noresource" is on every
        // terminating subscription, so it says nothing.
        assert_eq!(
            transfer_status_text(Some(TransferProgress::Failed), 486, "noresource"),
            "Transfer failed: 486"
        );
    }

    #[tokio::test]
    async fn the_call_page_offers_a_transfer() {
        // §5.6: the REFER goes out from the call the user is looking
        // at, so the control belongs on that call's page.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Transfer"),
            "the call page has no transfer control:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_transfer_panel_offers_both_flavours() {
        // The blind transfer is one step; the attended one needs a
        // consultation first, so it is offered as a separate button.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let transfer =
            button_at(&output, "Transfer").expect("the call page has no transfer button");
        click_at(&mut app, &ctx, transfer);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Transfer call to"),
            "the transfer popup did not open:\n{text}"
        );
        assert!(
            button_at(&output, "Blind transfer").is_some(),
            "there is no blind transfer:\n{text}"
        );
        assert!(
            button_at(&output, "Attended transfer").is_some(),
            "there is no attended transfer:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_transfer_offers_the_pbx_feature_code() {
        // The hardware phone's way: the app types the code and the
        // server does the transfer. The C++ has the same third method,
        // for the same reason — a server that does not honour a REFER
        // is a server this gets through.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let transfer =
            button_at(&output, "Transfer").expect("the call page has no transfer button");
        click_at(&mut app, &ctx, transfer);

        // Two frames: the first one is egui's sizing pass for the
        // popup, and it is drawn invisible.
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        let code = button_at(&output, "PBX feature code").expect("there is no feature-code method");
        assert!(
            text.contains("Transfer call to"),
            "the transfer popup did not open:\n{text}"
        );

        click_at(&mut app, &ctx, code);
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Transfer by feature code"),
            "the feature-code phase did not open:\n{text}"
        );
        assert!(
            button_at(&output, "Send the code").is_some(),
            "there is no button that sends the code:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_attended_transfer_says_how_to_finish_it() {
        // The user's report: both calls are on the screen and there is
        // no way to tell how the transfer is finished. The popup says
        // where the consultation is and offers the button.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        // The transfer is open and the consultation is dialling.
        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());
        app.transfer.target = "200".to_string();

        // Two frames: the first one is egui's sizing pass for the
        // popup, and it is drawn invisible.
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Consulting"),
            "the transfer popup did not open:\n{text}"
        );
        assert!(
            text.contains("Complete transfer"),
            "the popup does not say how the transfer is finished:\n{text}"
        );

        // The target answers.
        let mut answered = CallEvent::new(CallEventType::CallAnswered);
        answered.call_id = "call-2".to_string();
        answered.call_direction = Some(Direction::Outgoing);
        answered.call_state = "connected".to_string();
        bus.publish("acct-ui-1", answered);
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Consultation answered"),
            "the popup does not say the target answered:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_transfer_popup_says_the_original_call_is_on_hold() {
        // "I can hear the called line and the ring tone in the same
        // time. Normal is calling leg went hold." — the original leg
        // goes on hold, and the popup says so, because a leg that goes
        // quiet without saying why looks like a fault.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());
        app.transfer.target = "200".to_string();

        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("on hold"),
            "the popup does not say the original call is on hold:\n{text}"
        );
    }

    /// The consultation of an attended transfer, as the app sees it.
    fn a_consultation_that_is_answered() -> CallEvent {
        let mut answered = CallEvent::new(CallEventType::CallAnswered);
        answered.call_id = "call-2".to_string();
        answered.call_direction = Some(Direction::Outgoing);
        answered.call_state = "connected".to_string();
        answered
    }

    /// The consultation ringing: the target is being called and has not
    /// answered yet.
    fn a_consultation_that_is_ringing() -> CallEvent {
        let mut ringing = CallEvent::new(CallEventType::OutgoingCallRinging);
        ringing.call_id = "call-2".to_string();
        ringing.call_direction = Some(Direction::Outgoing);
        ringing.call_state = "ringing".to_string();
        ringing
    }

    /// The consultation dying: the transferee destination hung up, or
    /// cancelled, or the call failed with an error code.
    fn a_consultation_that_ended() -> CallEvent {
        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-2".to_string();
        ended.call_direction = Some(Direction::Outgoing);
        ended.call_state = "ended".to_string();
        ended.sip_code = 487;
        ended
    }

    #[tokio::test]
    async fn the_transfer_popup_closes_when_the_consultation_dies() {
        // The user's report: "if transferee dest does cancel the call
        // with cancel or other error code - complete transfer and
        // cancel consultation still presented".
        //
        // The consultation is gone, so the popup must not keep
        // offering a transfer that cannot work — and the original leg
        // comes off the hold we put on it.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());
        app.transfer.source_held = true;
        app.transfer.target = "200".to_string();

        // The consultation is answered: the popup offers the transfer.
        bus.publish("acct-ui-1", a_consultation_that_is_answered());
        frame(&mut app, &ctx);
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        assert!(
            screen_text(&output).contains("Complete transfer"),
            "the popup does not offer the transfer:\n{}",
            screen_text(&output)
        );

        // And then it dies.
        bus.publish("acct-ui-1", a_consultation_that_ended());
        frame(&mut app, &ctx);
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            !text.contains("Complete transfer"),
            "the popup still offers the transfer:\n{text}"
        );
        assert!(
            !text.contains("Cancel consultation"),
            "the popup still offers to cancel a consultation that is over:\n{text}"
        );
        assert!(
            !app.transfer.open,
            "the popup is still open after the consultation died"
        );
        assert!(
            !app.transfer.source_held,
            "the original call is still on hold after the consultation died"
        );
        assert!(
            app.status.contains("consultation ended"),
            "the app does not say what happened: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_transfer_popup_does_not_offer_a_transfer_for_a_dead_consultation() {
        // The consultation died while the popup was closed, and the
        // popup is then shown with the consultation the app still
        // remembers: the buttons it offers are for a call that is not
        // there, and they must not be there.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        bus.publish("acct-ui-1", a_consultation_that_ended());
        frame(&mut app, &ctx);

        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());

        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            !text.contains("Complete transfer"),
            "the popup offers a transfer to a consultation that is over:\n{text}"
        );
        assert!(
            text.contains("consultation ended"),
            "the popup does not say what happened:\n{text}"
        );
    }

    #[tokio::test]
    async fn a_dead_consultation_cannot_be_transferred() {
        // "If user hit complete transfer that hanging up the call." — a
        // REFER for a call that is over is a transfer that cannot work,
        // and §5.6 takes the original leg down with it. So the app must
        // not send one.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        // The consultation is placed and then dies.
        app.transfer.consultation_call_id = Some("call-2".to_string());
        bus.publish("acct-ui-1", a_consultation_that_ended());
        frame(&mut app, &ctx);

        let call = app
            .call_views
            .get("call-1")
            .cloned()
            .expect("the call is not there");
        app.complete_attended_transfer(&call);

        assert!(
            app.status.contains("nothing to transfer"),
            "the app does not say why: {}",
            app.status
        );
        assert!(
            !app.transfer.refer_sent,
            "the app handed a dead consultation to the server"
        );
    }

    #[tokio::test]
    async fn a_consultation_that_has_not_rung_yet_cannot_be_transferred() {
        // The `Replaces` names the consultation's dialog by its
        // Call-ID and its two tags (RFC 3891 §3.1), and the peer's tag
        // arrives with the `180 Ringing`. Before that there is no
        // dialog to point at: the server would answer "no route to
        // target".
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        // The consultation has been placed, and the app has not heard
        // from it yet.
        app.transfer.consultation_call_id = Some("call-2".to_string());
        let call = app
            .call_views
            .get("call-1")
            .cloned()
            .expect("the call is not there");
        app.complete_attended_transfer(&call);

        assert!(
            app.status.contains("not rung yet"),
            "the app does not say why: {}",
            app.status
        );
        assert!(
            !app.transfer.refer_sent,
            "the app handed an unnamed consultation to the server"
        );
    }

    #[tokio::test]
    async fn the_transfer_can_be_completed_while_the_target_is_ringing() {
        // The user's request: hear the target ring, say "complete the
        // transfer", and let the server do the rest. The C++ waits for
        // the answer (`_consultState === "answered"`); here the target
        // only has to be **ringing**.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());

        // The consultation rings.
        bus.publish("acct-ui-1", a_consultation_that_is_ringing());
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Ringing the target"),
            "the popup does not say the target is ringing:\n{text}"
        );
        assert!(
            text.contains("can be completed now"),
            "the popup does not offer the transfer while the target is ringing:\n{text}"
        );

        // And the button is there and **live**: a button that cannot
        // work must not be there, and this one can.
        let button = button_at(&output, "Complete transfer").expect("there is no transfer button");
        assert!(
            button.width() > 0.0,
            "the transfer button has no width: {button:?}"
        );
        let complete = app
            .call_views
            .get("call-1")
            .cloned()
            .expect("the call is not there");
        assert!(
            app.can_complete_transfer("call-2"),
            "the transfer cannot be completed while the target is ringing"
        );
        // The call is not registered in this test, so the REFER cannot
        // go out — but the app must have tried, which is the proof
        // that the button is live.
        app.complete_attended_transfer(&complete);
        assert!(
            app.status.contains("did not start"),
            "the app did not try to send the transfer: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_transfer_button_is_not_live_before_the_target_rings() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        run_a_call_that_stays_up(&bus, "call-1").await;
        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());

        // The consultation has been placed and the app has not heard
        // from it yet.
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("once the target rings"),
            "the popup does not say when the transfer can be completed:\n{text}"
        );
        assert!(
            !app.can_complete_transfer("call-2"),
            "the transfer can be completed before the target rings"
        );
    }

    #[tokio::test]
    async fn the_consultation_dying_after_the_refer_is_the_servers_business() {
        // Once the REFER has gone out, the server has the transfer: it
        // was told to take the consultation over, and it reports how
        // that went over the NOTIFY. The consultation dying is then
        // what the server does when it bridges — not the user calling
        // the transfer off.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.transfer.open = true;
        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.consultation_call_id = Some("call-2".to_string());
        app.transfer.source_held = true;
        // The REFER has gone out.
        app.transfer.refer_sent = true;

        bus.publish("acct-ui-1", a_consultation_that_ended());
        frame(&mut app, &ctx);

        assert!(
            app.status.contains("the server has the transfer"),
            "the app did not say who has the transfer now: {}",
            app.status
        );
        assert!(
            !app.status.contains("called off"),
            "the app says the transfer was called off, but the user did not call it off: {}",
            app.status
        );
        assert!(
            app.transfer.source_held,
            "the original leg came off the hold while the server is bridging"
        );
    }

    #[tokio::test]
    async fn a_transfer_that_failed_puts_the_original_call_back_on_the_line() {
        // §5.6: a transfer that failed leaves the original call up —
        // and the leg was put on hold for the consultation, so the
        // hold comes off: the user is talking to that peer again.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        app.transfer.source_call_id = "call-1".to_string();
        app.transfer.source_held = true;

        let mut progress = CallEvent::new(CallEventType::TransferProgress);
        progress.call_id = "call-1".to_string();
        progress.transfer_progress = Some(TransferProgress::Failed);
        progress.transfer_code = 503;
        progress.transfer_reason = "Service Unavailable".to_string();
        bus.publish("acct-ui-1", progress);
        frame(&mut app, &ctx);

        assert!(
            !app.transfer.source_held,
            "the original call is still on hold after a transfer that failed"
        );
    }

    #[test]
    fn the_diagnosis_does_not_move_the_buttons_under_it() {
        // The sentence appears and disappears as the levels move, and
        // the user reported the transfer field jumping about while
        // they were typing into it. The space the sentence is given
        // does not change, so nothing under it moves.
        let ctx = egui::Context::default();

        let height_of = |text: &str| {
            let mut height = 0.0;
            // The window has a size: without a screen rect, egui lays
            // the central panel out with no height at all.
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(1100.0, 700.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    draw_diagnosis(ui, text);
                    height = ui.min_rect().height();
                });
            });
            // The fonts this frame have to be handed on, or egui
            // complains that they were dropped.
            output.textures_delta.clear();
            height
        };
        let empty = height_of("");
        let short =
            height_of("The peer is sending silence — there is nothing on the line to hear.");
        let long = height_of(
            "The path is dropping the audio: 206 of the peer's 1050 frames never arrived (20%). \
             With G.722 every lost frame leaves the peer's decoder out of step.",
        );

        assert_eq!(empty, short, "the diagnosis changed the height of the page");
        assert_eq!(
            empty, long,
            "a long diagnosis changed the height of the page"
        );
    }

    #[tokio::test]
    async fn the_banner_says_what_the_transfer_is_doing() {
        // The progress comes over the NOTIFY (RFC 3515 §3.4), and the
        // banner is where the user sees it.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        bus.publish(
            "acct-ui-1",
            transfer_event("call-1", TransferProgress::Ringing, 180, ""),
        );
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Transferring… new target ringing"),
            "the banner does not say the transfer is ringing:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_banner_says_when_the_target_cannot_be_reached() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        run_a_call_that_stays_up(&bus, "call-1").await;
        frame(&mut app, &ctx);

        bus.publish(
            "acct-ui-1",
            transfer_event("call-1", TransferProgress::Failed, 100, "noresource"),
        );
        frame(&mut app, &ctx);

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Transfer failed: no route to target"),
            "the banner does not say the target could not be reached:\n{text}"
        );
    }

    #[tokio::test]
    async fn an_incoming_call_rings() {
        // A call that rings and makes no sound is a call the user does
        // not know about. The C++ plays a ringtone too
        // (`RingtonePlayer`).
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut incoming = incoming_event();
        incoming.call_id = "call-ring".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        assert_eq!(app.ringing.as_deref(), Some("call-ring"));
        assert!(app.sound.is_playing(), "the incoming call did not ring");

        // Answering it stops the ringtone.
        let mut ok = CallEvent::new(CallEventType::CallAnswered);
        ok.call_id = "call-ring".to_string();
        bus.publish("acct-ui-1", ok);
        frame(&mut app, &ctx);

        assert!(
            app.ringing.is_none(),
            "the ringtone went on after the call was answered"
        );
        assert!(!app.sound.is_playing(), "the ringtone did not stop");
    }

    #[tokio::test]
    async fn an_account_can_have_its_own_ringtone() {
        // The point of a per-account ringtone: two accounts can be
        // told apart by the sound that comes for them.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        app.config.audio.ringtone_file = r"C:\sounds\global.wav".to_string();
        app.accounts[0].ringtone_file = r"C:\sounds\office.wav".to_string();

        let sound = app.ringtone_sound_for(&account_id);
        match sound {
            qsoftphone_media::Sound::Ringtone { file: Some(path) } => assert_eq!(
                path,
                std::path::PathBuf::from(r"C:\sounds\office.wav"),
                "the account's own ringtone was not used"
            ),
            _ => panic!("the account's own ringtone was not used"),
        }

        // An account with no file of its own falls back to the app's.
        app.accounts[0].ringtone_file.clear();
        match app.ringtone_sound_for(&account_id) {
            qsoftphone_media::Sound::Ringtone { file: Some(path) } => assert_eq!(
                path,
                std::path::PathBuf::from(r"C:\sounds\global.wav"),
                "the app's ringtone was not used"
            ),
            _ => panic!("the app's ringtone was not used"),
        }

        // And with neither, the built-in tone: a softphone with no
        // ringtone file still rings.
        app.config.audio.ringtone_file.clear();
        assert!(
            matches!(
                app.ringtone_sound_for(&account_id),
                qsoftphone_media::Sound::Ringtone { file: None }
            ),
            "the built-in tone was not used"
        );
    }

    #[tokio::test]
    async fn the_account_page_has_a_ringtone_field() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        app.view = View::Account;

        // The ringtone is a block of its own, folded away until it is
        // asked for.
        open_block(&mut app, &ctx, "RING TONE");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Ringtone file"),
            "the account page has no ringtone field:\n{text}"
        );
    }

    #[tokio::test]
    async fn an_outgoing_call_that_is_ringing_has_a_ringback() {
        // The peer's `180 Ringing` carried no SDP: there is no early
        // media to hear, so the softphone makes its own sound — the
        // C++'s `RingbackPlayer`.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut ringing = CallEvent::new(CallEventType::OutgoingCallRinging);
        ringing.call_id = "call-out".to_string();
        ringing.call_direction = Some(Direction::Outgoing);
        ringing.has_early_media = false;
        bus.publish("acct-ui-1", ringing);
        frame(&mut app, &ctx);

        assert_eq!(app.ringing.as_deref(), Some("call-out"));
        assert!(
            app.sound.is_playing(),
            "the outgoing call did not ring back at the user"
        );
    }

    #[tokio::test]
    async fn an_outgoing_call_with_early_media_has_no_ringback() {
        // The peer is sending audio: there is something to hear, and a
        // ringback on top of it is two rings at once.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut ringing = CallEvent::new(CallEventType::OutgoingCallRinging);
        ringing.call_id = "call-out".to_string();
        ringing.call_direction = Some(Direction::Outgoing);
        ringing.has_early_media = true;
        bus.publish("acct-ui-1", ringing);
        frame(&mut app, &ctx);

        assert!(app.ringing.is_none());
        assert!(
            !app.sound.is_playing(),
            "the ringback played over the early media"
        );
    }

    #[tokio::test]
    async fn the_settings_have_a_ringtone() {
        // The ringtone is a setting: the file, and how loud it is.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.config.audio.ringtone_file = "C:/sounds/desk.wav".to_string();
        app.config.audio.ringtone_volume = 0.25;
        app.config.audio.ringback_volume = 0.5;
        app.view = View::Settings;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);

        assert!(
            text.contains("RINGTONE"),
            "the settings page has no ringtone section:\n{text}"
        );
        assert!(
            text.contains("Ringtone file"),
            "the settings page has no ringtone file field:\n{text}"
        );
        assert!(
            text.contains("25%"),
            "the ringtone level does not say where it is:\n{text}"
        );
        assert!(
            text.contains("50%"),
            "the ringback level does not say where it is:\n{text}"
        );
    }

    #[tokio::test]
    async fn the_settings_page_can_browse_for_a_ringtone() {
        // The C++ has a "Browse…" button next to the ringtone field
        // (`SettingsWindow.qml`): the operating system's own file
        // dialog, so the user does not have to type a path into a
        // field and get it wrong.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Settings;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Browse"),
            "the settings page has no browse button:\n{text}"
        );
        assert!(
            button_at(&output, "Browse…").is_some(),
            "the browse button is not a button:\n{text}"
        );
        // And the way back to the built-in tone.
        assert!(
            button_at(&output, "Reset").is_some(),
            "the settings page has no reset button:\n{text}"
        );
        // The row has to fit: a button that is off the right edge of
        // the window is a button nobody can click.
        let browse = button_at(&output, "Browse…").expect("no browse button");
        assert!(
            browse.max.x <= 1100.0,
            "the browse button is off the window: {browse:?}"
        );
        let reset = button_at(&output, "Reset").expect("no reset button");
        assert!(
            reset.max.x <= 1100.0,
            "the reset button is off the window: {reset:?}"
        );
    }

    #[tokio::test]
    async fn the_account_page_can_browse_for_a_ringtone() {
        // The per-account ringtone is ours, not the C++'s — but it
        // gets the same buttons, or one ringtone would be picked by
        // typing and the other by clicking.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.view = View::Account;
        // The ringtone is a block of its own, folded away until it is
        // asked for.
        open_block(&mut app, &ctx, "RING TONE");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Browse"),
            "the account page has no browse button:\n{text}"
        );
        assert!(
            button_at(&output, "Browse…").is_some(),
            "the browse button is not a button:\n{text}"
        );
        let browse = button_at(&output, "Browse…").expect("no browse button");
        assert!(
            browse.max.x <= 1100.0,
            "the browse button is off the window: {browse:?}"
        );
    }

    #[tokio::test]
    async fn a_picked_file_becomes_the_ringtone() {
        // The dialog answers on its own thread and the answer is
        // drained at the top of the frame, like every other event.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.picker.deliver(Picked::File {
            target: Target::AppRingtone,
            path: std::path::PathBuf::from(r"C:\sounds\desk.wav"),
        });
        frame(&mut app, &ctx);

        assert_eq!(
            app.config.audio.ringtone_file, r"C:\sounds\desk.wav",
            "the picked file did not become the ringtone"
        );
        assert!(
            app.status.contains("desk.wav"),
            "the app did not say what it took: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn a_picked_file_becomes_the_accounts_ringtone() {
        // An account's ringtone goes into the editor, like every
        // other field of it: the account is saved when the user says
        // so.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        let account_id = app.accounts[0].id.clone();

        app.picker.deliver(Picked::File {
            target: Target::AccountRingtone {
                account_id: account_id.clone(),
            },
            path: std::path::PathBuf::from(r"C:\sounds\office.wav"),
        });
        frame(&mut app, &ctx);

        assert_eq!(
            app.edit_accounts[&account_id].ringtone_file, r"C:\sounds\office.wav",
            "the picked file did not become the account's ringtone"
        );
    }

    #[tokio::test]
    async fn a_pick_for_another_account_is_refused() {
        // The dialog is open while the user carries on with the app,
        // and they may remove the account behind it. A file picked for
        // an account that is not there must not land on another one.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.picker.deliver(Picked::File {
            target: Target::AccountRingtone {
                account_id: "acct-somebody-else".to_string(),
            },
            path: std::path::PathBuf::from(r"C:\sounds\office.wav"),
        });
        frame(&mut app, &ctx);

        assert!(
            app.edit_accounts
                .values()
                .all(|draft| draft.ringtone_file.is_empty()),
            "the file landed on the wrong account"
        );
        assert!(
            app.status.contains("removed"),
            "the app did not say what happened: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_played_is_refused() {
        // A file that is not a WAV the softphone can play is not
        // written into the settings: the ringtone must not become a
        // file that will not ring.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.picker.deliver(Picked::Failed {
            target: Target::AppRingtone,
            error: r"C:\sounds\notes.txt is not a WAV file".to_string(),
        });
        frame(&mut app, &ctx);

        assert!(
            app.config.audio.ringtone_file.is_empty(),
            "the bad file was written into the settings"
        );
        assert!(
            app.status.contains("not a WAV"),
            "the app did not say why: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_reset_button_puts_the_built_in_tone_back() {
        // The C++'s "Reset": the ringtone goes back to the default,
        // and the default is the built-in tone.
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        app.config.audio.ringtone_file = r"C:\sounds\desk.wav".to_string();
        app.view = View::Settings;
        let output = frame(&mut app, &ctx);
        let reset = button_at(&output, "Reset").expect("there is no reset button");
        click_at(&mut app, &ctx, reset);

        assert!(
            app.config.audio.ringtone_file.is_empty(),
            "the reset did not put the built-in tone back: {}",
            app.config.audio.ringtone_file
        );
        assert!(
            app.status.contains("built-in"),
            "the app did not say so: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn the_incoming_call_can_be_forwarded() {
        // A call that is still ringing can be sent somewhere else: a
        // `302 Moved Temporarily`, and the call is never answered.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();

        let mut incoming = incoming_event();
        incoming.call_id = "call-ring".to_string();
        bus.publish("acct-ui-1", incoming);

        // Two frames: the first one is egui's sizing pass for the
        // modal.
        frame(&mut app, &ctx);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Forward"),
            "the incoming call has no forward button:\n{text}"
        );

        // The button opens the target field.
        let forward = button_at(&output, "Forward").expect("the forward button is not there");
        click_at(&mut app, &ctx, forward);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Forward to"),
            "the forward did not ask for a target:\n{text}"
        );
    }

    /// The rule is the account's own, and it is findable.
    ///
    /// A rule the user cannot find is a rule that is never set, so it
    /// is a block of its own on the account page — with the number and
    /// the delay in it.
    #[tokio::test]
    async fn the_account_page_carries_the_forwarding_rule() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        app.view = View::Account;
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("FORWARDING"),
            "the account page has no forwarding block:\n{text}"
        );

        // The block is folded away until it is asked for.
        open_block(&mut app, &ctx, "FORWARDING");
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Forward to:"),
            "the forwarding block has no field for the number:\n{text}"
        );
        assert!(
            text.contains("seconds"),
            "the forwarding block has no field for the delay:\n{text}"
        );
    }

    /// The rule is saved with the account.
    ///
    /// The account is where the rule lives, so the store is where it
    /// has to end up — and the number and the delay are both of them.
    #[tokio::test]
    async fn the_forwarding_rule_is_saved_with_the_account() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        app.view = View::Account;

        let account = app.accounts[0].clone();
        {
            // The user fills the rule in.
            let draft = app.draft_of(&account);
            draft.forward_to = "200".to_string();
            draft.forward_delay_sec = "5".to_string();
        }
        // And presses Save.
        app.save_account(&account.id);

        let stored = app
            .accounts
            .iter()
            .find(|a| a.id == account.id)
            .expect("the account is gone");
        assert_eq!(stored.forward_to, "200");
        assert_eq!(stored.forward_delay_sec, 5);

        // And it comes back into the form the next time the account is
        // opened.
        reload_the_editor(&mut app);
        let draft = app.draft_of(&account);
        assert_eq!(draft.forward_to, "200");
        assert_eq!(draft.forward_delay_sec, "5");
    }

    /// A call the account forwards **at once** is not the user's to
    /// answer.
    ///
    /// The call is on its way to the target before the user hears it,
    /// so there is no modal and no call bar: a modal for a call that
    /// is gone is a modal the user cannot dismiss.
    #[tokio::test]
    async fn a_call_the_account_forwards_at_once_is_not_asked_for() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The rule: everything that comes in goes to 200, at once.
        app.accounts[0].forward_to = "200".to_string();
        app.accounts[0].forward_delay_sec = 0;

        let mut incoming = incoming_event();
        incoming.call_id = "call-fwd".to_string();
        bus.publish("acct-ui-1", incoming);

        frame(&mut app, &ctx);

        let call = app
            .call_views
            .get("call-fwd")
            .expect("the call is not in the list");
        assert_eq!(call.state, "forwarded");
        assert_eq!(call.forwarded_to, "200");
        assert!(
            app.incoming_call().is_none(),
            "the forwarded call is still asking for an answer"
        );
    }

    /// The history says what happened to a forwarded call.
    ///
    /// A call that was sent to 200 and a call that was let ring look
    /// the same otherwise, and they are not the same thing: the row
    /// says **Forwarded** and names the number it went to.
    #[tokio::test]
    async fn the_history_row_of_a_forwarded_call_says_so() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut record = CallRecord::from_incoming(
            "acct-ui-1",
            "call-fwd",
            "sip:6666@sip.example.com",
            "6666",
            "Alice",
            1_700_000_000_000,
            1_700_000_005_000,
            302,
            "",
            false,
        );
        record.forwarded_to = "200".to_string();
        app.history_rows = vec![record.clone()];
        app.view = View::History;

        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Forwarded"),
            "the row does not say the call was forwarded:\n{text}"
        );

        // The details name the number it went to.
        app.history_expanded = Some(record.id);
        let output = frame(&mut app, &ctx);
        let text = screen_text(&output);
        assert!(
            text.contains("Forwarded to: 200"),
            "the details do not name the number:\n{text}"
        );
    }

    /// A forwarded call is in the history — once.
    ///
    /// The `302` ends the call here: the app moved it on, and the peer
    /// will not say so, because a moved call is not a call that was
    /// hung up. The dialog may end later as well, and the row is the
    /// call's — not the end's.
    #[tokio::test]
    async fn a_forwarded_call_is_recorded_once() {
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        // The rule: everything that comes in goes to 200, at once.
        app.accounts[0].forward_to = "200".to_string();

        let mut incoming = incoming_event();
        incoming.call_id = "call-fwd".to_string();
        bus.publish("acct-ui-1", incoming);

        // The `302` goes out: the call ends here.
        let mut ended = CallEvent::new(CallEventType::CallEnded);
        ended.call_id = "call-fwd".to_string();
        ended.call_direction = Some(Direction::Incoming);
        ended.call_state = "ended".to_string();
        ended.sip_code = 302;
        ended.hangup_cause = "Moved Temporarily".to_string();
        bus.publish("acct-ui-1", ended.clone());

        // And the dialog ends later as well.
        bus.publish("acct-ui-1", ended);

        // The history is written on the runtime (§6), so the row is
        // there after a frame or two.
        let db = app.db.clone();
        let mut rows = Vec::new();
        for _ in 0..50 {
            frame(&mut app, &ctx);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            rows = HistoryStore::new(&db).recent(10).expect("the history");
            if !rows.is_empty() {
                break;
            }
        }

        assert_eq!(
            rows.len(),
            1,
            "the forwarded call is not in the history exactly once:\n{rows:?}"
        );
        let row = &rows[0];
        assert_eq!(row.forwarded_to, "200");
        assert_eq!(row.sip_code, 302);
        assert!(!row.answered);
        assert_eq!(row.direction, HistoryDirection::Incoming);
        // And the row says **Forwarded**, not **Missed**.
        assert_eq!(
            classify_result(
                row.direction,
                row.sip_code,
                row.duration_sec,
                row.answered,
                &row.hangup_cause,
                !row.forwarded_to.is_empty(),
            ),
            CallResult::Forwarded
        );
    }

    #[tokio::test]
    async fn a_redirect_without_a_target_says_so() {
        // An empty target is not a redirect to nowhere — it is a
        // mistake, and the user is told about it.
        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        let mut incoming = incoming_event();
        incoming.call_id = "call-ring".to_string();
        bus.publish("acct-ui-1", incoming);
        frame(&mut app, &ctx);

        let call = app.incoming_call().cloned().expect("no incoming call");
        app.redirect_call(&call);

        assert!(
            app.status.contains("no number"),
            "the app did not say what was wrong: {}",
            app.status
        );
    }

    // -- M6.18: the window is drawn when something happens --

    /// The first frame points the wake at the window.
    ///
    /// That is what makes an event from another thread draw it: the
    /// wake is a callback, and the callback is egui's own "draw again".
    #[tokio::test]
    async fn the_first_frame_wakes_the_window() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();

        assert!(
            !app.wake.is_armed(),
            "the wake was armed before the window existed"
        );
        frame(&mut app, &ctx);
        assert!(
            app.wake.is_armed(),
            "the first frame did not point the wake at the window"
        );
    }

    /// An event on the bus wakes the window.
    ///
    /// This is the whole of the "draw it when it changes" idea: the
    /// call comes in on another thread, and the window is drawn at once
    /// instead of at the next poll.
    #[tokio::test]
    async fn an_event_wakes_the_window() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (mut app, bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        frame(&mut app, &ctx);

        let woken = Arc::new(AtomicUsize::new(0));
        let seen = woken.clone();
        app.wake.set(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });

        bus.publish("acct-ui-1", incoming_event());
        assert_eq!(
            woken.load(Ordering::SeqCst),
            1,
            "the event did not wake the window"
        );
    }

    /// The window is drawn fast while something moves, and slowly when
    /// nothing does.
    ///
    /// The slow case is the one that costs: an idle window that is
    /// drawn ten times a second is a window that burns a few percent of
    /// a core for nothing.
    #[tokio::test]
    async fn the_window_is_drawn_fast_only_while_something_moves() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());

        // Nothing is moving: the events wake the window, and the poll
        // is only the safety net.
        assert_eq!(app.repaint_interval(), IDLE_POLL);
        assert!(
            IDLE_POLL >= std::time::Duration::from_millis(500),
            "an idle window is drawn too often: {IDLE_POLL:?}"
        );

        // The level meter moves: the window has to keep up with it.
        app.echo_test = EchoTest::Running;
        assert_eq!(app.repaint_interval(), LEVEL_POLL);
    }

    // -- M6.20: the status the app starts from --

    /// The accounts go back into the chosen status when the app closes.
    ///
    /// The next start then begins in a known state, and the state is
    /// the one the user chose — not the one the app happened to be in
    /// when the window was closed.
    #[tokio::test]
    async fn the_accounts_go_back_to_the_default_status_when_the_app_closes() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();

        // The user chose the status the app starts from.
        app.config.restore_status = "ready".to_string();
        // The account is somewhere else.
        app.set_account_status(&account_id, "online");
        assert_eq!(app.accounts[0].status, "online");

        // The app closes.
        app.leave_everything();

        assert_eq!(
            app.accounts[0].status, "ready",
            "the account was not put back into the status"
        );
        // And it is in the database as well: the next start reads it
        // from there.
        let accounts = AccountStore::new(&app.db).list().expect("the accounts");
        assert_eq!(
            accounts[0].status, "ready",
            "the status was not saved, so the next start would not see it"
        );
    }

    /// The reset is silent: nothing starts on the way out.
    ///
    /// The capture of the status that is **left** stops — that is the
    /// stop script — but the capture of the status the accounts are put
    /// back into must not start: the app is closing.
    #[tokio::test]
    async fn the_reset_does_not_start_the_capture() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();
        let marks = marks_file(&app, "restore-marks.txt");
        let _ = std::fs::remove_file(&marks);

        // Ready starts a capture; Online stops one.
        status_with_scripts(&mut app, "ready", &mark_command(&marks), "");
        status_with_scripts(&mut app, "online", "", &mark_command(&marks));
        app.config.restore_status = "ready".to_string();
        app.set_account_status(&account_id, "online");

        // The app closes.
        app.leave_everything();

        let hits = wait_for_marks(&marks, 1, 3000);
        assert_eq!(
            hits, 1,
            "the stop script of the status that was left did not run"
        );
        // A start script that must not run gets its chance to run.
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(
            marks_in(&marks),
            1,
            "the reset started the capture of the status it put the account back into"
        );
    }

    /// Without a chosen status, every account keeps the one it is in.
    #[tokio::test]
    async fn without_a_chosen_status_the_accounts_keep_their_own() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let account_id = app.accounts[0].id.clone();
        app.set_account_status(&account_id, "online");

        app.leave_everything();

        assert_eq!(
            app.accounts[0].status, "online",
            "the account was put back without being asked to"
        );
    }

    /// The settings page says what the status is for, and offers it.
    #[tokio::test]
    async fn the_settings_page_has_the_default_status_after_restore() {
        let (mut app, _bus) = build_app(tokio::runtime::Handle::current());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.view = View::Settings;

        let output = frame(&mut app, &ctx);
        assert!(
            text_at(&output, "Default status after restore").is_some(),
            "the settings page has no way to choose the status the app starts from:\n{}",
            screen_text(&output)
        );
    }
}
