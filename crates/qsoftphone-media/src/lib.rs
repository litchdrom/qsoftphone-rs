//! The media plane: RTP, G.711, G.722 and the sound card.
//!
//! M4 gave the softphone a voice. Before it, a call connected and
//! carried no sound at all: the SDP named a port that nothing was
//! bound to, and the peer sent its RTP into the void.
//!
//! M4.1 added the wideband codec: G.722 is 16 kHz of speech in 64
//! kbit/s, and it needs a codec that keeps a state, a frame that is
//! twice as big, and an RTP clock that does not move — RFC 3551
//! §4.5.2 keeps G.722 on the 8 kHz clock of the original
//! recommendation, so the RTP layer itself did not change at all.
//!
//! M4.2 added the **jitter buffer**: the frames wait in it before they
//! are played, the playout starts only once it holds enough of them,
//! a frame that never arrives is concealed, and the playout follows
//! the peer's clock. Without it a call connects and sounds as if it is
//! breaking up every twenty milliseconds.
//!
//! ## The shape of it
//!
//! A [`MediaSession`] owns three things:
//!
//! * an **RTP socket** — a UDP port, bound, and advertised in the
//!   SDP. The port has to be real: a port that is named but not
//!   bound is a port the peer's audio disappears into.
//! * the **negotiation** — which codec was agreed and which payload
//!   type the peer put it on.
//! * the **sound card** — the microphone that captures and the
//!   speaker that plays.
//!
//! ## The threads
//!
//! Four of them, and they are all somebody else's:
//!
//! * `cpal` runs the capture and the playback callbacks on a thread
//!   of its own — two threads.
//! * This crate runs one thread that turns the captured frames into
//!   RTP packets, and one that takes the received packets apart.
//!
//! None of them is the UI thread. The UI never blocks on any of this:
//! it asks the session to do something and carries on.
//!
//! ## What happens without a sound card
//!
//! The RTP still runs. The peer hears our silence — which is what a
//! muted microphone sends anyway — and the status line says that the
//! machine has no microphone. A call is not refused because a laptop
//! has no sound card; that is a fact about the laptop, not about the
//! call.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

pub mod audio;
pub mod camera;
pub mod codec;
pub mod directshow;
pub mod frame;
pub mod h264;
pub mod jitter;
pub mod rtp;
pub mod sound;
pub mod video;

pub use audio::{
    AudioError, AudioState, DeviceInfo, EchoReport, LevelSink, OutboundFrame, REMOTE_SESSION_HINT,
    REMOTE_SESSION_MIC_HINT, devices, is_remote_session, play_echo_test, play_test_sound,
};
pub use camera::{Camera, CameraDevice, CameraError, cameras};
pub use codec::Codec;
pub use frame::VideoFrame;
pub use h264::{H264Decoder, H264Encoder, H264Error};
pub use rtp::RtpSocket;
pub use sound::{
    Sound, SoundError, SoundOptions, SoundPlayer, read_wav, ringback_samples, ringtone_samples,
};
pub use video::{VideoCodec, VideoConfig, VideoError, VideoSession, VideoStatus};

/// How long the receiving thread waits before it looks at the stop
/// flag again.
///
/// It is short on purpose: the playout has to notice that the buffer
/// is running low, and it has to notice it before the speaker runs
/// dry.
const READ_TIMEOUT: Duration = Duration::from_millis(5);

/// How many frames may wait in the jitter buffer.
///
/// Twelve frames are 240 ms — enough to hold a burst. A peer whose
/// packets arrive in a clump (a PBX that echoes from a buffer, or a
/// path that holds them) sends ten or more at once, and a buffer that
/// is shallower than the burst throws the excess away: the frames are
/// dropped on our side and have to be concealed, which is a hole in
/// the audio that no amount of decoding can fill in.
///
/// The delay of the call is a different thing — that is the playout
/// delay, and it is kept small on purpose.
const MAX_JITTER_FRAMES: usize = 12;

/// How long one frame of audio is.
///
/// Twenty milliseconds, for every codec: G.711's frame is 160 samples
/// at 8 kHz and G.722's is 320 samples at 16 kHz, and both are 20 ms
/// on the wire.
///
/// The sender waits this long for each frame, so it is the clock the
/// RTP runs on when there is no microphone to run it.
const FRAME_PERIOD: Duration = Duration::from_millis(20);

/// How long the sender sleeps when the next frame of silence is not due
/// yet.
///
/// Short on purpose: Windows' timers are coarse, and a long sleep
/// overshoots the deadline. The sender sends the frames that are due
/// when it wakes, so the clock stays right either way — but it wakes
/// more often, and it stops when it is told to.
const SILENCE_POLL: Duration = Duration::from_millis(2);

/// What the media of a call should be.
#[derive(Debug, Clone)]
pub struct MediaConfig {
    /// The codecs to offer, in preference order.
    ///
    /// The first one this build speaks is what the offer names first.
    /// When the peer answers with another one of these, that one is
    /// used — the peer has the last word.
    pub codecs: Vec<Codec>,
    /// The microphone to use. `None` is the system default.
    pub microphone: Option<String>,
    /// The speaker to use. `None` is the system default.
    pub speaker: Option<String>,
    /// The microphone gain, as a multiplier.
    ///
    /// 1.0 is no change. Above 1.0 is a **preamp** — the microphone
    /// turned up, which is what a quiet microphone needs — up to
    /// [`audio::MAX_GAIN`].
    pub microphone_gain: f32,
    /// The speaker gain, as a multiplier.
    ///
    /// 1.0 is no change; above 1.0 is the speaker turned up.
    pub speaker_gain: f32,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            codecs: Codec::ALL.to_vec(),
            microphone: None,
            speaker: None,
            microphone_gain: 1.0,
            speaker_gain: 1.0,
        }
    }
}

/// What the media of a call is doing, for the user interface.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaStatus {
    /// The codec that was agreed.
    pub codec: Codec,
    /// The payload type the peer put that codec on.
    pub payload_type: u8,
    /// The local RTP port.
    pub port: u16,
    /// Where the RTP is going, once the peer has said.
    pub remote: Option<String>,
    /// Whether the audio is running.
    pub running: bool,
    /// The microphone, if one could be opened.
    pub microphone: Option<String>,
    /// The speaker, if one could be opened.
    pub speaker: Option<String>,
    /// Why there is no audio, if there is none.
    ///
    /// A machine with no sound card is not a failure of the call —
    /// it is a line in the status bar.
    pub problem: Option<String>,
    /// Whether the microphone is muted.
    pub mic_muted: bool,
    /// Whether the speaker is muted.
    pub speaker_muted: bool,
    /// Whether the call is on hold.
    ///
    /// The hold is a state of its own, and not a mute: the stream
    /// keeps running and carries silence.
    pub held: bool,
    /// The loudest sample the **peer** sent, from 0.0 to 1.0.
    ///
    /// Zero means the peer sent silence for the whole call. That is a
    /// fact about the peer, and it is the difference between "the sound
    /// card is broken" and "there was nothing to hear".
    pub incoming_peak: f32,
    /// The level of the **last** frame the peer sent, from 0.0 to 1.0.
    ///
    /// This is the live level: it is what the meter on the call page
    /// shows.
    pub incoming_level: f32,
    /// The loudest sample the **microphone** picked up, from 0.0 to 1.0.
    ///
    /// Zero means the peer heard nothing from us.
    pub outgoing_peak: f32,
    /// The loudest sample we **sent**, from 0.0 to 1.0.
    ///
    /// The microphone's level after the gain: what the peer hears.
    /// The two numbers differ as soon as the gain is not 1.0, and the
    /// difference is the preamp.
    pub sent_peak: f32,
    /// The microphone gain, as a multiplier.
    ///
    /// 1.0 is no change, and above 1.0 is the microphone turned up.
    pub microphone_gain: f32,
    /// The speaker gain, as a multiplier.
    ///
    /// 1.0 is no change, and above 1.0 is the speaker turned up.
    pub speaker_gain: f32,
    /// The loudest sample the **speaker** was given, from 0.0 to 1.0.
    ///
    /// This is after the gain and after the resampler: the last number
    /// before the sound card. Zero means the audio stopped somewhere
    /// between the peer's packet and the speaker.
    pub played_peak: f32,
    /// How many frames the peer never sent.
    ///
    /// The holes in the peer's sequence numbers. Zero means the path
    /// carried everything; a number that grows means the audio is
    /// being dropped on the way here, which with a stateful codec
    /// (G.722) is worse than it sounds — every lost frame puts the
    /// decoder at the other end out of step.
    pub peer_lost: usize,
    /// How many frames the peer did send.
    ///
    /// The other half of [`MediaStatus::peer_lost`]: the two together
    /// say how much of the peer's audio the path carried.
    pub peer_received: usize,
}

impl MediaStatus {
    /// A one-line description, for the call row.
    pub fn summary(&self) -> String {
        if let Some(problem) = &self.problem {
            return format!("Media: {problem}");
        }
        let mut line = format!("Media: {}", self.codec.name());
        if !self.running {
            line.push_str(" — not started");
        }
        if self.held {
            line.push_str(" — on hold");
        }
        if self.mic_muted || self.speaker_muted {
            let mut parts = Vec::new();
            if self.mic_muted {
                parts.push("mic muted");
            }
            if self.speaker_muted {
                parts.push("speaker muted");
            }
            line.push_str(&format!(" — {}", parts.join(", ")));
        }
        line
    }
}

/// The media of one call.
///
/// It is a handle: cloning it is cheap, and every method takes
/// `&self`. That matters because the user interface reads the status
/// of a call while the call itself is still being set up on another
/// thread — and §6 of the brief forbids the interface waiting for
/// anything.
///
/// The parts the interface touches — the mute flags, the codec, the
/// running flag — are atomics. The parts that are written once, when
/// the session starts, are behind short locks that are never held
/// while a device is being opened.
#[derive(Clone)]
pub struct MediaSession {
    inner: Arc<MediaInner>,
}

/// Everything a session owns.
struct MediaInner {
    /// The RTP socket. The port is what the SDP advertises.
    socket: RtpSocket,
    /// The state the audio threads share.
    state: Arc<AudioState>,
    /// The codec that was agreed.
    codec: AtomicU8,
    /// The payload type the peer put that codec on.
    payload_type: AtomicU8,
    /// Where the RTP goes.
    remote: Mutex<Option<SocketAddr>>,
    /// The synchronisation source of our stream.
    ssrc: u32,
    /// Whether the audio is running.
    running: AtomicBool,
    /// Why there is no audio, if there is none.
    problem: Mutex<Option<String>>,
    /// The names of the devices that were opened.
    microphone_name: Mutex<Option<String>>,
    speaker_name: Mutex<Option<String>>,
    /// The threads and the devices.
    running_parts: Mutex<Option<Running>>,
    /// Whether the call's numbers have been said.
    ///
    /// The call is logged when the media stops, and again when the
    /// session is dropped — and the session is dropped right after it
    /// stops. One flag, so the log says what happened **once**: a log
    /// that says every call ended twice is a log nobody can count.
    logged: AtomicBool,
}

/// The threads and the devices of a running session.
struct Running {
    /// The thread that puts the captured frames on the wire.
    sender: Option<JoinHandle<()>>,
    /// The thread that takes the received packets apart.
    receiver: Option<JoinHandle<()>>,
    /// The microphone. It has to be kept alive: dropping the stream
    /// stops the capture.
    microphone: Option<audio::Microphone>,
    /// The speaker, for the same reason.
    speaker: Option<audio::Speaker>,
    /// The flag the threads watch.
    stop: Arc<AtomicBool>,
}

impl MediaSession {
    /// A session with a bound RTP socket.
    ///
    /// This binds a UDP port. It does not open the sound card and it
    /// does not start any thread — that happens in
    /// [`MediaSession::start`], once the call is answered.
    pub fn new(config: &MediaConfig) -> Result<Self, AudioError> {
        let socket = RtpSocket::bind().map_err(|e| AudioError::Backend(e.to_string()))?;
        let codec = config.codecs.first().copied().unwrap_or(Codec::Pcmu);
        let state = Arc::new(AudioState::new(config.microphone_gain, config.speaker_gain));
        // The frame is bigger for G.722 and for Opus, and the playout
        // buffer is measured in frames — so the state has to know the
        // codec even before the negotiation says which one it is.
        state.set_frame_samples(codec.frame_samples());

        Ok(Self {
            inner: Arc::new(MediaInner {
                socket,
                state,
                codec: AtomicU8::new(codec.code()),
                payload_type: AtomicU8::new(codec.payload_type()),
                remote: Mutex::new(None),
                ssrc: rtp::random_ssrc(),
                running: AtomicBool::new(false),
                problem: Mutex::new(None),
                microphone_name: Mutex::new(None),
                speaker_name: Mutex::new(None),
                running_parts: Mutex::new(None),
                logged: AtomicBool::new(false),
            }),
        })
    }

    /// The port the SDP has to advertise.
    ///
    /// It is bound — this is not a placeholder. A port that is named
    /// but not bound is a port the peer's audio disappears into.
    pub fn local_port(&self) -> u16 {
        self.inner.socket.port()
    }

    /// The codec this session speaks.
    pub fn codec(&self) -> Codec {
        Codec::from_code(self.inner.codec.load(Ordering::Relaxed))
    }

    /// The payload type the peer put that codec on.
    pub fn payload_type(&self) -> u8 {
        self.inner.payload_type.load(Ordering::Relaxed)
    }

    /// The synchronisation source of our stream.
    pub fn ssrc(&self) -> u32 {
        self.inner.ssrc
    }

    /// Record what the negotiation settled on.
    ///
    /// The codec is one both ends speak, and the payload type is the
    /// peer's own — a peer that put G.711 on a dynamic number has to
    /// have that number echoed back.
    pub fn negotiate(&self, codec: Codec, payload_type: u8) {
        self.inner.codec.store(codec.code(), Ordering::Relaxed);
        self.inner
            .payload_type
            .store(payload_type, Ordering::Relaxed);
        // The frame is bigger for G.722, and the playout buffer is
        // measured in frames — so the state has to know the codec
        // even on a machine with no sound card to ask.
        self.inner.state.set_frame_samples(codec.frame_samples());
    }

    /// Where the RTP is going.
    pub fn set_remote(&self, address: &str, port: u16) -> Result<(), AudioError> {
        let remote = resolve(address, port)?;
        *self.inner.remote.lock().expect("remote lock") = Some(remote);
        Ok(())
    }

    /// The state the audio threads share.
    pub fn audio_state(&self) -> Arc<AudioState> {
        self.inner.state.clone()
    }

    /// Mute or unmute the microphone.
    pub fn set_mic_muted(&self, muted: bool) {
        self.inner.state.set_mic_muted(muted);
    }

    /// Mute or unmute the speaker.
    pub fn set_speaker_muted(&self, muted: bool) {
        self.inner.state.set_speaker_muted(muted);
    }

    /// Whether the microphone is muted.
    pub fn mic_muted(&self) -> bool {
        self.inner.state.mic_muted()
    }

    /// Whether the speaker is muted.
    pub fn speaker_muted(&self) -> bool {
        self.inner.state.speaker_muted()
    }

    /// Put the call on hold, or take it off the hold.
    ///
    /// A hold is not a mute: the stream keeps running — the peer has to
    /// see it, or it tears the call down — and it carries silence
    /// instead of the user's voice.
    pub fn set_held(&self, held: bool) {
        self.inner.state.set_held(held);
    }

    /// Whether the call is on hold.
    pub fn held(&self) -> bool {
        self.inner.state.held()
    }

    /// Set the microphone gain.
    pub fn set_microphone_gain(&self, gain: f32) {
        self.inner.state.set_mic_gain(gain);
    }

    /// Set the speaker gain.
    pub fn set_speaker_gain(&self, gain: f32) {
        self.inner.state.set_speaker_gain(gain);
    }

    /// Start the audio.
    ///
    /// This opens the sound card, which takes a moment, and it starts
    /// the two RTP threads. It must **not** be called on the UI
    /// thread: opening a device is a slow operation and §6 of the
    /// brief forbids blocking the interface.
    ///
    /// A machine with no sound card is not an error: the RTP still
    /// runs, and the status says what is missing.
    pub fn start(&self, config: &MediaConfig) {
        {
            let running = self.inner.running_parts.lock().expect("running lock");
            if running.is_some() {
                return;
            }
        }

        let mut problems: Vec<String> = Vec::new();

        let microphone = match audio::open_microphone(
            config.microphone.as_deref(),
            self.inner.state.clone(),
            self.codec(),
        ) {
            Ok(microphone) => {
                *self.inner.microphone_name.lock().expect("microphone lock") =
                    Some(microphone.name().to_string());
                // The sending thread needs to know: with no microphone,
                // no frame is ever going to arrive from the capture
                // side, and the sender has to make the silence itself.
                self.inner.state.set_has_microphone(true);
                Some(microphone)
            }
            Err(e) => {
                // A remote session without a microphone redirection is
                // the one case where the reason is worth saying: the
                // device is not missing, it was never redirected.
                let mut problem = e.to_string();
                if audio::is_remote_session() {
                    problem.push_str(" (");
                    problem.push_str(audio::REMOTE_SESSION_MIC_HINT);
                    problem.push(')');
                }
                problems.push(problem);
                self.inner.state.set_has_microphone(false);
                None
            }
        };

        let speaker = match audio::open_speaker(
            config.speaker.as_deref(),
            self.inner.state.clone(),
            self.codec(),
        ) {
            Ok(speaker) => {
                *self.inner.speaker_name.lock().expect("speaker lock") =
                    Some(speaker.name().to_string());
                Some(speaker)
            }
            Err(e) => {
                problems.push(e.to_string());
                None
            }
        };

        *self.inner.problem.lock().expect("problem lock") = if problems.is_empty() {
            None
        } else {
            Some(problems.join("; "))
        };

        self.start_transport_with(microphone, speaker);
    }

    /// Start the RTP without the sound card.
    ///
    /// The transport is the part that matters to a peer: it is what
    /// carries the voice. A machine with no microphone still sends
    /// silence, and a test that wants to watch the RTP on its own
    /// does not want the microphone mixed in.
    pub fn start_transport(&self) {
        {
            let running = self.inner.running_parts.lock().expect("running lock");
            if running.is_some() {
                return;
            }
        }
        self.start_transport_with(None, None);
    }

    /// Start the RTP threads, with the devices they belong to.
    fn start_transport_with(
        &self,
        microphone: Option<audio::Microphone>,
        speaker: Option<audio::Speaker>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let socket = self.inner.socket.shared();

        // The sending thread: the captured frames, onto the wire.
        let sender = {
            let socket = socket.clone();
            let state = self.inner.state.clone();
            let stop = stop.clone();
            let codec = self.codec();
            let mut sender =
                rtp::RtpSender::new(socket.clone(), codec, self.payload_type(), self.ssrc());
            if let Some(remote) = *self.inner.remote.lock().expect("remote lock") {
                sender.set_remote(remote);
            }
            std::thread::Builder::new()
                .name("qsoftphone-rtp-send".to_string())
                .spawn(move || sender_loop(socket, sender, state, stop, codec))
                .ok()
        };

        // The receiving thread: the packets, into the speaker.
        let receiver = {
            let socket = socket.clone();
            let state = self.inner.state.clone();
            let stop = stop.clone();
            let codec = self.codec();
            let payload_type = self.payload_type();
            std::thread::Builder::new()
                .name("qsoftphone-rtp-receive".to_string())
                .spawn(move || receiver_loop(socket, state, codec, payload_type, stop))
                .ok()
        };

        let mut running = self.inner.running_parts.lock().expect("running lock");
        if running.is_some() {
            // Somebody else won the race; undo ours.
            stop.store(true, Ordering::Relaxed);
            if let Some(sender) = sender {
                let _ = sender.join();
            }
            if let Some(receiver) = receiver {
                let _ = receiver.join();
            }
            return;
        }
        *running = Some(Running {
            sender,
            receiver,
            microphone,
            speaker,
            stop,
        });
        self.inner.running.store(true, Ordering::Relaxed);
    }

    /// Stop the audio.
    ///
    /// The threads are asked to finish and the sound card is closed.
    /// The RTP socket stays bound — the session may be started again.
    pub fn stop(&self) {
        let running = self
            .inner
            .running_parts
            .lock()
            .expect("running lock")
            .take();
        let Some(running) = running else {
            return;
        };

        running.stop.store(true, Ordering::Relaxed);
        self.inner.state.wake_sender();

        if let Some(sender) = running.sender {
            let _ = sender.join();
        }
        if let Some(receiver) = running.receiver {
            let _ = receiver.join();
        }
        // Dropping the streams closes the devices.
        drop(running.microphone);
        drop(running.speaker);
        self.inner.running.store(false, Ordering::Relaxed);
        // There is no microphone any more, so the sender's silence
        // takes over — until the session is stopped, which it is.
        self.inner.state.set_has_microphone(false);

        self.log_the_call();
    }

    /// Say what the call's media did.
    ///
    /// A call that ended in silence says so here: how many frames the
    /// peer sent, how many never arrived, and how many samples of
    /// silence the speaker had to play. Without this, a broken call is
    /// a thing that has to be guessed at from the outside.
    ///
    /// It is said **once**: the media stops, and the session is
    /// dropped right after it, and a log that says every call ended
    /// twice is a log nobody can count.
    fn log_the_call(&self) {
        if !self.inner.logged.swap(true, Ordering::Relaxed) {
            log_the_call(&self.inner.state);
        }
    }

    /// Whether the audio is running.
    pub fn is_running(&self) -> bool {
        self.inner.running.load(Ordering::Relaxed)
    }

    /// What the media is doing, for the user interface.
    pub fn status(&self) -> MediaStatus {
        MediaStatus {
            codec: self.codec(),
            payload_type: self.payload_type(),
            port: self.local_port(),
            remote: self
                .inner
                .remote
                .lock()
                .expect("remote lock")
                .map(|address| address.to_string()),
            running: self.is_running(),
            microphone: self
                .inner
                .microphone_name
                .lock()
                .expect("microphone lock")
                .clone(),
            speaker: self
                .inner
                .speaker_name
                .lock()
                .expect("speaker lock")
                .clone(),
            problem: self.inner.problem.lock().expect("problem lock").clone(),
            mic_muted: self.mic_muted(),
            speaker_muted: self.speaker_muted(),
            held: self.held(),
            incoming_peak: self.inner.state.inbound_peak(),
            incoming_level: self.inner.state.inbound_level(),
            outgoing_peak: self.inner.state.outbound_peak(),
            sent_peak: self.inner.state.sent_peak(),
            microphone_gain: self.inner.state.mic_gain(),
            speaker_gain: self.inner.state.speaker_gain(),
            played_peak: self.inner.state.played_peak(),
            peer_lost: self.inner.state.frames_lost(),
            peer_received: self.inner.state.frames_received(),
        }
    }
}

impl Drop for MediaInner {
    fn drop(&mut self) {
        // The threads have to be told to finish before the socket
        // they are using goes away. This runs when the last handle
        // to the session is dropped — the media belongs to the call,
        // not to one of its owners.
        if let Some(running) = self.running_parts.get_mut().expect("running lock").take() {
            running.stop.store(true, Ordering::Relaxed);
            self.state.wake_sender();
            if let Some(sender) = running.sender {
                let _ = sender.join();
            }
            if let Some(receiver) = running.receiver {
                let _ = receiver.join();
            }
        }
        // The session may be dropped without `stop()` being called —
        // when the account is unregistered in the middle of a call —
        // and the call's numbers have to be said either way. When it
        // was stopped, they have already been said.
        if !self.logged.swap(true, Ordering::Relaxed) {
            log_the_call(&self.state);
        }
    }
}

/// Say what the call's media did.
///
/// A call that ended in silence says so here: how many frames the peer
/// sent, how many never arrived, and how many samples of silence the
/// speaker had to play. Without this, a broken call is a thing that has
/// to be guessed at from the outside.
///
/// The **sent** count is here for the same reason: a call that received
/// plenty and sent nothing is a call the peer heard silence on, and
/// that is the difference between a broken microphone and a broken
/// network.
fn log_the_call(state: &AudioState) {
    let received = state.frames_received();
    let concealed = state.frames_concealed();
    let underruns = state.playout_underruns();
    let sent = state.frames_sent();
    let sent_silence = state.frames_sent_silence();
    let lost = state.frames_lost();
    // How loud it was, in both directions. A call that received plenty
    // and heard nothing is a call the peer was silent on, and a call
    // that sent plenty and was heard as nothing is a call our
    // microphone was silent on.
    let incoming = state.inbound_peak();
    let outgoing = state.outbound_peak();
    let played = state.played_peak();

    if received == 0 && concealed == 0 && underruns == 0 && sent == 0 {
        // Nothing was ever played and nothing was ever sent: the call
        // had no media at all.
        return;
    }

    info!(
        received,
        sent,
        sent_silence,
        concealed,
        lost,
        underruns,
        incoming_peak = incoming,
        outgoing_peak = outgoing,
        played_peak = played,
        "the call's media stopped"
    );
}

/// The sending thread: the captured frames, onto the wire.
///
/// A call with **no microphone** still sends. The RTP clock is what
/// tells the peer the call is alive, and a peer that stops hearing RTP
/// hangs up — so the sender makes the silence itself, on the frame
/// clock, when there is no capture side to make it for it.
///
/// That is not an edge case: it is what a remote session without a
/// microphone redirection is, and it is what a machine with no sound
/// card is.
fn sender_loop(
    _socket: Arc<std::net::UdpSocket>,
    mut sender: rtp::RtpSender,
    state: Arc<AudioState>,
    stop: Arc<AtomicBool>,
    codec: Codec,
) {
    // The encoder is here for the silence: the codec's own silence
    // frame, from its own encoder, so that a stateful codec (G.722)
    // stays in step with the decoder at the other end.
    let mut encoder = codec.encoder();

    // When the next frame of silence is due.
    //
    // This matters more than it looks. Windows' timers are coarse — a
    // 20 ms wait can take 31 ms — and a sender that simply waits
    // 20 ms between frames therefore runs the RTP clock at half
    // speed: the peer hears our voice stretched and full of holes,
    // and its jitter buffer drops what we send. So the frames are
    // sent when they are **due**, and a frame that is overdue is sent
    // at once: the clock then stays in step with the wall clock, even
    // though the waits are coarse.
    let mut due = Instant::now() + FRAME_PERIOD;

    while !stop.load(Ordering::Relaxed) {
        match state.wait_for_outbound(FRAME_PERIOD) {
            Some(frame) => {
                if let Err(e) = sender.send_frame(&frame.payload, frame.silent) {
                    warn!(error = %e, "an RTP packet could not be sent");
                } else {
                    state.count_frame_sent(false);
                }
                // The capture is the clock when there is one: its frames
                // arrive when the sound card hands them over.
                due = Instant::now() + FRAME_PERIOD;
            }
            None => {
                if state.has_microphone() {
                    // The frame is late. Wait for it rather than put a
                    // hole in the middle of real audio.
                    continue;
                }
                // There is no microphone, so no frame is ever coming.
                // The call still has to send, and it has to send on
                // time.
                let now = Instant::now();
                if now < due {
                    std::thread::sleep((due - now).min(SILENCE_POLL));
                    continue;
                }
                // Every frame that is due is sent now, so that a coarse
                // wait does not turn into a slow clock.
                while due <= Instant::now() {
                    let frame = encoder.encode_silence();
                    // The silence the sender makes itself is silence,
                    // and it says so: the marker bit has to know where
                    // a talk starts, and this is not one.
                    if let Err(e) = sender.send_frame(&frame, true) {
                        warn!(error = %e, "an RTP packet could not be sent");
                        break;
                    }
                    state.count_frame_sent(true);
                    due += FRAME_PERIOD;
                }
            }
        }
    }
    debug!("the RTP sender has stopped");
}

/// The receiving thread: the packets, into the speaker.
fn receiver_loop(
    socket: Arc<std::net::UdpSocket>,
    state: Arc<AudioState>,
    codec: Codec,
    payload_type: u8,
    stop: Arc<AtomicBool>,
) {
    if socket.set_read_timeout(Some(READ_TIMEOUT)).is_err() {
        warn!("the RTP socket would not take a read timeout");
    }

    let mut buffer = [0u8; 2048];
    // The decoder is stateful for G.722: it has to see every frame in
    // order, from the first one, or the sound is noise.
    let mut decoder = codec.decoder();
    // The frames that arrived, waiting for their turn. The jitter
    // buffer knows which frame comes next, so a frame that arrives
    // late is put back in its place and a frame that never arrives is
    // noticed.
    let mut jitter = jitter::JitterBuffer::new(MAX_JITTER_FRAMES);
    while !stop.load(Ordering::Relaxed) {
        match rtp::receive(&socket, &mut buffer) {
            Ok(Some((_from, packet))) => {
                // A peer may put something else on the same port —
                // RTCP, or a second stream. Only our own payload
                // type is audio we understand.
                if packet.payload_type != payload_type {
                    continue;
                }
                state.count_frame_received();
                let lost_before = jitter.lost();
                jitter.push(jitter::Frame {
                    sequence: packet.sequence_number,
                    timestamp: packet.timestamp,
                    payload: packet.payload,
                });
                // The holes in the peer's sequence numbers are the
                // frames that never arrived. They are the peer's loss,
                // and they are told apart from the frames we hid.
                let lost_after = jitter.lost();
                if lost_after > lost_before {
                    state.count_frames_lost(lost_after - lost_before);
                }
            }
            Ok(None) => {
                // Not an RTP packet. Ignore it.
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // Nothing arrived in time.
            }
            Err(e) => {
                warn!(error = %e, "the RTP socket failed");
                break;
            }
        }

        // The playout: decode the frames that are due, in order, and
        // keep the buffer at its target.
        drain_jitter(&mut jitter, &mut decoder, &state);
    }
    debug!("the RTP receiver has stopped");
}

/// Decode the frames that are due, and conceal the ones that are lost.
///
/// This is the playout step of the receiving thread. It is a function
/// of its own so that it can be tested without a socket.
///
/// The buffer is the jitter delay — the audio waits here before it
/// goes to the speaker. Decoding only while the buffer is below the
/// target is what makes the wait work: the frames that arrive in the
/// meantime wait in the jitter buffer, and the playout takes them when
/// it needs them.
fn drain_jitter(
    jitter: &mut jitter::JitterBuffer,
    decoder: &mut codec::Decoder,
    state: &AudioState,
) {
    while state.inbound_samples() < state.playout_target_samples() {
        match jitter.take() {
            Some(frame) => {
                let pcm = decoder.decode(&frame.payload);
                state.push_inbound(&pcm);
            }
            None => {
                // The frame has not arrived. A frame that is late is
                // not a frame that is lost: while there is still audio
                // in the buffer, wait for it.
                if state.inbound_samples() >= state.frame_samples() {
                    break;
                }
                // The playout is about to run dry. But a frame is only
                // lost if the peer is still sending: if nothing has
                // come after it, the peer may have stopped, and
                // inventing audio for it would be wrong.
                if jitter.depth() == 0 {
                    break;
                }
                // The frame is lost. The decoder has to take a step
                // anyway, or it falls out of step with the encoder at
                // the other end — and for G.722 that means noise for
                // the rest of the call.
                jitter.skip();
                state.count_frame_concealed();
                let pcm = decoder.conceal();
                state.push_inbound(&pcm);
            }
        }
    }
}

/// Turn an address and a port into a socket address.///
/// The address may be a name — `example.com` — which is resolved
/// here. The peer may sit behind a NAT, and then the name in its SDP
/// is the one that resolves to the public address.
fn resolve(address: &str, port: u16) -> Result<SocketAddr, AudioError> {
    use std::net::ToSocketAddrs;

    let host = address.trim().trim_start_matches('[').trim_end_matches(']');
    let target = format!("{host}:{port}");
    target
        .to_socket_addrs()
        .map_err(|e| AudioError::Backend(format!("{target} does not resolve: {e}")))?
        .next()
        .ok_or_else(|| AudioError::Backend(format!("{target} does not resolve")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_binds_a_real_port() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        assert_ne!(session.local_port(), 0);
        assert!(session.local_port() > 1024);
    }

    #[test]
    fn a_call_with_no_microphone_still_sends() {
        // The RTP clock is what tells the peer the call is alive, and
        // a peer that stops hearing RTP hangs up. A machine with no
        // sound card — and a remote session whose microphone was not
        // redirected — has to send **silence**, not nothing at all.
        //
        // This is the bug: the sending thread used to wait for a frame
        // that was never going to arrive, and the wire stayed empty.
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");

        // Somewhere for the RTP to arrive.
        let listener = std::net::UdpSocket::bind("127.0.0.1:0").expect("listener");
        listener
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("timeout");
        let port = listener.local_addr().expect("addr").port();

        session.set_remote("127.0.0.1", port).expect("remote");
        // The transport, and no sound card: this is the remote
        // session, and the machine with no microphone.
        session.start_transport();

        let mut buffer = [0u8; 1500];
        let (read, _from) = listener
            .recv_from(&mut buffer)
            .expect("no RTP arrived — the call is sending nothing at all");

        // The RTP header is twelve bytes without extensions, and what
        // is behind it is µ-law silence.
        assert!(read > 12, "the packet was empty");
        assert_eq!(
            &buffer[12..read],
            &[0xFF; 160],
            "the packet was not silence"
        );

        session.stop();
    }

    #[test]
    fn a_call_with_no_microphone_keeps_the_clock_running() {
        // More than one frame: the clock is what matters. A peer that
        // sees one packet and then nothing hangs up.
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");

        let listener = std::net::UdpSocket::bind("127.0.0.1:0").expect("listener");
        listener
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("timeout");
        let port = listener.local_addr().expect("addr").port();

        session.set_remote("127.0.0.1", port).expect("remote");
        session.start_transport();

        let mut buffer = [0u8; 1500];
        let mut frames = 0;
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if listener.recv_from(&mut buffer).is_ok() {
                frames += 1;
            }
        }

        assert!(
            frames >= 3,
            "only {frames} frames arrived in half a second — the clock is not running"
        );

        session.stop();
    }

    #[test]
    fn a_call_with_no_microphone_runs_the_clock_at_the_right_rate() {
        // The RTP clock has to run at fifty frames a second. A sender
        // that waits twenty milliseconds between the frames does not
        // manage that on Windows, where the timers are coarse and a
        // twenty millisecond wait can take thirty-one — and then the
        // peer hears our voice stretched and full of holes.
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");

        let listener = std::net::UdpSocket::bind("127.0.0.1:0").expect("listener");
        listener
            .set_read_timeout(Some(Duration::from_millis(50)))
            .expect("timeout");
        let port = listener.local_addr().expect("addr").port();

        session.set_remote("127.0.0.1", port).expect("remote");
        session.start_transport();

        let mut buffer = [0u8; 1500];
        let mut frames = 0;
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(1000) {
            if listener.recv_from(&mut buffer).is_ok() {
                frames += 1;
            }
        }
        let rate = frames as f64 / started.elapsed().as_secs_f64();

        // Fifty frames a second is twenty milliseconds each. Some room
        // for a machine that is busy, and a rate that a clock running
        // at half speed could never reach.
        assert!(
            rate >= 40.0,
            "the clock ran at {rate:.1} frames a second — it has to be fifty"
        );

        session.stop();
    }

    #[test]
    fn the_default_config_offers_every_codec() {
        let config = MediaConfig::default();
        assert_eq!(
            config.codecs,
            vec![Codec::Pcmu, Codec::Pcma, Codec::G722, Codec::Opus]
        );
    }

    #[test]
    fn the_negotiation_can_change_the_codec_and_the_payload_type() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        assert_eq!(session.codec(), Codec::Pcmu);
        assert_eq!(session.payload_type(), 0);

        session.negotiate(Codec::Pcma, 8);
        assert_eq!(session.codec(), Codec::Pcma);
        assert_eq!(session.payload_type(), 8);

        // A peer that put G.711 on a dynamic number.
        session.negotiate(Codec::Pcma, 96);
        assert_eq!(session.payload_type(), 96);
    }

    #[test]
    fn a_late_frame_is_waited_for_rather_than_concealed() {
        // A frame that has not arrived yet may be on its way. The
        // playout only gives up on it when the audio in the buffer
        // runs out — and until then a late frame is used, not
        // concealed.
        let state = AudioState::default();
        let mut jitter = jitter::JitterBuffer::new(5);
        let mut decoder = Codec::Pcmu.decoder();

        // The peer sends frame 1 and frame 3; frame 2 is late.
        jitter.push(jitter::Frame {
            sequence: 1,
            timestamp: 160,
            payload: vec![0xFF; 160],
        });
        jitter.push(jitter::Frame {
            sequence: 3,
            timestamp: 480,
            payload: vec![0xFF; 160],
        });

        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(state.inbound_samples(), 160, "frame 1 was not decoded");

        // There is still slack, so frame 2 is waited for.
        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(
            state.inbound_samples(),
            160,
            "the late frame was concealed while there was still slack"
        );

        // And now it turns up.
        jitter.push(jitter::Frame {
            sequence: 2,
            timestamp: 320,
            payload: vec![0xFF; 160],
        });
        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(state.inbound_samples(), 480, "the late frame was not used");
    }

    #[test]
    fn a_frame_that_never_arrives_is_concealed() {
        // The other side of the rule: when the playout has run out of
        // patience, and the peer is still sending, the frame is lost
        // and the decoder takes a step anyway — otherwise it falls out
        // of step with the encoder at the other end.
        let state = AudioState::default();
        let mut jitter = jitter::JitterBuffer::new(5);
        let mut decoder = Codec::Pcmu.decoder();

        // The peer sends frame 1 and frame 3. Frame 2 never arrives.
        jitter.push(jitter::Frame {
            sequence: 1,
            timestamp: 160,
            payload: vec![0xFF; 160],
        });
        jitter.push(jitter::Frame {
            sequence: 3,
            timestamp: 480,
            payload: vec![0xFF; 160],
        });
        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(state.inbound_samples(), 160);

        // The card plays what was there, and frame 2 is not coming.
        state.take_inbound();
        drain_jitter(&mut jitter, &mut decoder, &state);
        // The concealment (160) and frame 3 (160).
        assert_eq!(
            state.inbound_samples(),
            320,
            "the lost frame was not concealed"
        );
    }

    #[test]
    fn a_peer_that_stops_sending_is_not_concealed() {
        // The other half of the rule: a frame that will never arrive
        // is not a lost frame when the peer has stopped sending — it
        // is the end of the stream. Inventing audio for it would be
        // wrong, and the playout is silent either way.
        let state = AudioState::default();
        let mut jitter = jitter::JitterBuffer::new(5);
        let mut decoder = Codec::Pcmu.decoder();

        jitter.push(jitter::Frame {
            sequence: 1,
            timestamp: 160,
            payload: vec![0xFF; 160],
        });
        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(state.inbound_samples(), 160);

        // The card plays it, and nothing more comes.
        state.take_inbound();
        drain_jitter(&mut jitter, &mut decoder, &state);
        assert_eq!(
            state.inbound_samples(),
            0,
            "audio was invented for a peer that stopped sending"
        );
    }

    #[test]
    fn the_mute_flags_are_kept() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        assert!(!session.mic_muted());
        assert!(!session.speaker_muted());

        session.set_mic_muted(true);
        session.set_speaker_muted(true);
        assert!(session.mic_muted());
        assert!(session.speaker_muted());

        let status = session.status();
        assert!(status.mic_muted);
        assert!(status.speaker_muted);
        assert!(
            status.summary().contains("mic muted"),
            "{}",
            status.summary()
        );
    }

    #[test]
    fn the_status_says_when_there_is_no_media() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        let status = session.status();
        assert!(!status.running);
        assert!(status.problem.is_none());
        assert!(
            status.summary().contains("not started"),
            "{}",
            status.summary()
        );
    }

    #[test]
    fn the_remote_address_is_resolved() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        session.set_remote("127.0.0.1", 4000).expect("resolve");
        let status = session.status();
        assert_eq!(status.remote.as_deref(), Some("127.0.0.1:4000"));
    }

    #[test]
    fn an_address_that_does_not_resolve_is_an_error() {
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        let outcome = session.set_remote("this-host-does-not-exist.invalid", 4000);
        assert!(outcome.is_err());
    }

    #[test]
    fn a_session_without_a_sound_card_still_runs() {
        // The machine may have no microphone at all. The RTP has to
        // run anyway: the call is a call.
        let session = MediaSession::new(&MediaConfig::default()).expect("a session");
        session.set_remote("127.0.0.1", 4000).expect("resolve");
        session.start(&MediaConfig::default());
        assert!(session.is_running());
        session.stop();
        assert!(!session.is_running());
    }
}
