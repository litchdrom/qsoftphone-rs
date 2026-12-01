//! The video plane: the codec, the settings, and the session.
//!
//! The video is a **second stream** beside the audio: a second socket,
//! a second port, a second sender. The SDP names both, and the peer
//! reads two `m=` lines out of it.
//!
//! ## The codec
//!
//! **H264** is the one this build speaks (RFC 6184). It is carried by
//! Cisco's own codec, through the `openh264` crate — see
//! [`crate::h264`].
//!
//! ## The clock
//!
//! The video clock is **90 kHz**, whatever the frame rate is (RFC 6184
//! §8.1): 3000 units are a frame at 30 fps and 6000 at 15. The
//! timestamp on the wire is on that clock, and the frame rate is only
//! how often the frames come.
//!
//! ## The marker bit
//!
//! It means something else here than it does for the audio, and the
//! difference is the whole of the receiving side (RFC 6184 §5.1):
//!
//! * for audio, the marker is on the **first** packet of a talkspurt;
//! * for video, the marker is on the **last** packet of an access unit.
//!
//! So the marker is what says that a frame is **complete**. The
//! receiver gathers the NAL units until the marker arrives, and only
//! then hands the frame to the decoder. A frame that is decoded half
//! way is not a frame.
//!
//! ## The threads
//!
//! Three of them, and none of them is the interface thread (§3, §6):
//!
//! * the **camera** reads frames on a thread of its own — the system's
//!   capture call blocks until a frame is ready;
//! * the **sender** encodes the frames and puts them on the wire;
//! * the **receiver** takes the packets apart, decodes them, and leaves
//!   the newest frame where the interface can find it.
//!
//! The frames to the interface are **polled**, not pushed: the
//! interface asks for the newest frame once a frame, and a frame that
//! is late is dropped rather than shown. A picture that is a third of
//! a second late is not the call any more.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use rtc::rtp::codec::h264::{H264Packet, H264Payloader};
use rtc::rtp::packetizer::{Depacketizer, Packetizer, new_packetizer};
use rtc::rtp::sequence::new_random_sequencer;
use rtc::shared::marshal::{Marshal, Unmarshal};
use tracing::{debug, warn};

use crate::camera::{Camera, CameraError};
use crate::frame::VideoFrame;
use crate::h264::{H264Decoder, H264Encoder, H264Error};
use crate::rtp::{RtpSocket, random_ssrc};

/// The MTU of the video stream.
///
/// 1200 bytes: the RTP header and a payload that fits in one datagram
/// without the IP fragmentation that a larger one would cause. RFC
/// 6184 does not fix a size — what matters is that a fragment of a NAL
/// unit fits in a packet, and that the packet fits in the path.
const VIDEO_MTU: usize = 1200;

/// How long the receiver waits for a packet before it looks at the stop
/// flag again.
///
/// It is short enough that the video stops promptly when the call ends,
/// and long enough that an idle call does not spin on the socket.
const READ_TIMEOUT: Duration = Duration::from_millis(100);

/// How often the sender asks the codec for a keyframe.
///
/// The codec codes the first frame of a stream as a keyframe and every
/// frame after it as a difference — so a peer that joined the call
/// late, or that lost the first packet, has nothing to decode from
/// and never will. A keyframe every two seconds is what puts it back
/// in the picture, and it costs a few kilobytes a second on a stream
/// that is already running.
const KEYFRAME_PERIOD: Duration = Duration::from_secs(2);

/// A video codec the softphone can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264 (RFC 6184).
    H264,
}

impl VideoCodec {
    /// Every codec this build speaks, in the order it offers them.
    pub const ALL: &'static [VideoCodec] = &[VideoCodec::H264];

    /// The name the user reads.
    pub fn name(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H264",
        }
    }

    /// The codec with that name, if this build speaks it.
    ///
    /// The settings file keeps the codecs as names — it is a plain JSON
    /// document the user may edit by hand — and the media plane wants
    /// them as its own type.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "h264" => Some(VideoCodec::H264),
            _ => None,
        }
    }

    /// The payload type the codec is offered on.
    ///
    /// A **dynamic** number: 96 is the first of the 96–127 range that
    /// RFC 3551 §8.1 keeps for the codecs that are not in the static
    /// table, and H.264 is not.
    pub fn payload_type(self) -> u8 {
        96
    }

    /// The clock rate of the codec, in Hz.
    ///
    /// Every video codec runs on the 90 kHz clock of RFC 6184 §8.1.
    pub fn clock_rate(self) -> u32 {
        90_000
    }

    /// The `rtpmap` line's contents: `H264/90000`.
    pub fn rtpmap(self) -> String {
        format!("{}/{}", self.name(), self.clock_rate())
    }

    /// The `fmtp` parameters, when the codec has any.
    ///
    /// H.264 has two that matter (RFC 6184 §8.1): the
    /// **packetization-mode**, which is 1 for a packetizer that
    /// fragments a NAL unit (FU-A), and the **profile-level-id**,
    /// which says what the encoder is allowed to produce. The
    /// baseline profile at level 3.1 is what a desk phone and a
    /// softphone both understand.
    pub fn fmtp(self) -> Option<String> {
        match self {
            VideoCodec::H264 => Some("packetization-mode=1;profile-level-id=42e01f".to_string()),
        }
    }
}

/// What the video of a call should be.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoConfig {
    /// The video codecs to offer, in preference order.
    pub codecs: Vec<VideoCodec>,
    /// The camera the picture comes from. `None` is the first camera
    /// the machine has.
    pub source: Option<String>,
    /// The bit rate, in bits per second.
    pub bitrate: u32,
    /// The frame rate, in frames per second.
    pub framerate: u32,
    /// The width of the picture, in pixels.
    pub width: u32,
    /// The height of the picture, in pixels.
    pub height: u32,
    /// Whether video is on at all.
    ///
    /// Off is the ordinary case: a call is a voice call until somebody
    /// turns the camera on.
    pub enabled: bool,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            codecs: VideoCodec::ALL.to_vec(),
            source: None,
            bitrate: 256_000,
            framerate: 15,
            width: 640,
            height: 480,
            enabled: false,
        }
    }
}

/// Why the video could not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    /// There is no camera to take the picture from.
    NoCamera(String),
    /// The codec refused.
    Codec(String),
    /// The peer said something this build cannot use.
    Peer(String),
    /// The socket could not be bound, or the address does not resolve.
    Socket(String),
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VideoError::NoCamera(why) => write!(f, "no camera: {why}"),
            VideoError::Codec(why) => write!(f, "the video codec refused: {why}"),
            VideoError::Peer(why) => write!(f, "the peer: {why}"),
            VideoError::Socket(why) => write!(f, "the video socket: {why}"),
        }
    }
}

impl std::error::Error for VideoError {}

/// What the video of a call is doing, for the user interface.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VideoStatus {
    /// The codec that was agreed.
    pub codec: Option<VideoCodec>,
    /// The payload type the peer put it on.
    pub payload_type: u8,
    /// The local RTP port of the video stream.
    pub port: u16,
    /// Where the video RTP is going, once the peer has said.
    pub remote: Option<String>,
    /// Whether the video is running.
    pub running: bool,
    /// The camera the picture comes from.
    pub source: Option<String>,
    /// The size of the picture, once the camera has said what it gives.
    ///
    /// The camera is asked for a size; it may give another one — a
    /// camera that does not do 480p gives 360p — and the picture that
    /// goes on the wire is the one the camera gave.
    pub picture: Option<(u32, u32)>,
    /// Why there is no video, if there is none.
    ///
    /// A machine with no camera is not a failure of the call — it is a
    /// line in the status bar, the way a missing microphone is.
    pub problem: Option<String>,
    /// How many frames we sent.
    pub frames_sent: usize,
    /// How many frames the peer sent.
    pub frames_received: usize,
    /// The packets the peer never sent.
    ///
    /// The holes in the peer's sequence numbers. Zero means the path
    /// carried everything; a number that grows means the picture is
    /// being torn on the way here.
    pub frames_lost: usize,
}

impl VideoStatus {
    /// A one-line description, for the call row.
    pub fn summary(&self) -> String {
        if let Some(problem) = &self.problem {
            return format!("Video: {problem}");
        }
        let Some(codec) = self.codec else {
            return "Video: off".to_string();
        };
        let mut line = format!("Video: {}", codec.name());
        if let Some((width, height)) = self.picture {
            line.push_str(&format!(" {width}x{height}"));
        }
        if !self.running {
            line.push_str(" — not started");
        }
        line
    }
}

/// The video of one call: the second RTP stream, the encoder, the
/// camera and the decoder.
///
/// It is a handle: cloning it is cheap, and every method takes
/// `&self`. That matters because the user interface reads the status
/// of a call — and the frame that is on the screen — while the call
/// itself is still being set up on another thread, and §6 of the brief
/// forbids the interface waiting for anything.
pub struct VideoSession {
    inner: Arc<VideoInner>,
}

/// A copy of the handle.
///
/// The session belongs to the **call**, not to one of its owners: the
/// call layer keeps a handle, the interface keeps another, and the
/// watcher keeps a third. So a copy is a copy and nothing more — the
/// session is not stopped because one of its owners let go of it.
impl Clone for VideoSession {
    fn clone(&self) -> Self {
        self.inner.handles.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}
/// Everything a session owns.
struct VideoInner {
    /// The RTP socket of the video stream. The port is what the SDP
    /// advertises.
    socket: RtpSocket,
    /// What the video should be.
    config: VideoConfig,
    /// The codec that was agreed.
    codec: Mutex<VideoCodec>,
    /// The payload type the peer put that codec on.
    payload_type: AtomicU8,
    /// Where the video RTP goes.
    remote: Mutex<Option<SocketAddr>>,
    /// The parameter sets the peer sent in its SDP.
    ///
    /// They are handed to the decoder with the first picture that
    /// arrives, and then they are gone: the stream carries its own
    /// from the first keyframe on.
    parameter_sets: Mutex<Option<Vec<u8>>>,
    /// The synchronisation source of the video stream.
    ssrc: u32,
    /// Whether the video is running.
    running: AtomicBool,
    /// The flag the threads watch.
    stop: AtomicBool,
    /// The threads, and the camera they hold.
    parts: Mutex<Option<Running>>,
    /// The newest frame the peer sent.
    frame: Mutex<Option<Arc<VideoFrame>>>,
    /// How many frames went out.
    frames_sent: AtomicUsize,
    /// How many frames came in.
    frames_received: AtomicUsize,
    /// How many packets the peer never sent.
    frames_lost: AtomicUsize,
    /// Why there is no video, if there is none.
    problem: Mutex<Option<String>>,
    /// The frame that was put in by hand, waiting to go on the wire.
    ///
    /// The newest one wins: a frame that is still waiting when the next
    /// one arrives is dropped, because a picture that is late is not the
    /// call any more.
    outbound: Mutex<Option<VideoFrame>>,
    /// The camera the picture comes from.
    source: Mutex<Option<String>>,
    /// The size of the picture the camera gave.
    picture: Mutex<Option<(u32, u32)>>,
    /// How many handles there are.
    ///
    /// The session is a handle and a handle is copied. The session
    /// belongs to the call, not to one of its owners, so only the last
    /// handle lets go of it — the count is what says which that is.
    handles: AtomicUsize,
}

/// The threads and the camera of a running session.
struct Running {
    /// The thread that puts the encoded frames on the wire.
    ///
    /// It is kept and not read: the thread has to outlive the call
    /// that started it, and the camera below is what says when it is
    /// to stop.
    _sender: JoinHandle<()>,
    /// The thread that takes the received packets apart.
    _receiver: JoinHandle<()>,
    /// The camera. It has to be kept alive: dropping it stops the
    /// capture.
    ///
    /// `None` when the transport was started without a camera — the
    /// picture still arrives, it is just not the one this machine takes.
    camera: Option<Arc<Camera>>,
}

impl VideoSession {
    /// A session for a call.
    ///
    /// The socket is bound here, and its port is what goes into the
    /// SDP: a port that is named but not bound is a port the peer's
    /// video disappears into.
    ///
    /// # Errors
    ///
    /// A machine with no free UDP port. Nothing else can fail yet: the
    /// camera and the codec are opened in [`VideoSession::start`], when
    /// the call is answered.
    pub fn new(config: VideoConfig) -> Result<Self, VideoError> {
        let socket = RtpSocket::bind().map_err(|e| VideoError::Socket(e.to_string()))?;
        let codec = config.codecs.first().copied().unwrap_or(VideoCodec::H264);

        Ok(Self {
            inner: Arc::new(VideoInner {
                socket,
                config,
                codec: Mutex::new(codec),
                payload_type: AtomicU8::new(codec.payload_type()),
                remote: Mutex::new(None),
                parameter_sets: Mutex::new(None),
                ssrc: random_ssrc(),
                running: AtomicBool::new(false),
                stop: AtomicBool::new(false),
                parts: Mutex::new(None),
                frame: Mutex::new(None),
                frames_sent: AtomicUsize::new(0),
                frames_received: AtomicUsize::new(0),
                frames_lost: AtomicUsize::new(0),
                problem: Mutex::new(None),
                outbound: Mutex::new(None),
                source: Mutex::new(None),
                picture: Mutex::new(None),
                handles: AtomicUsize::new(1),
            }),
        })
    }

    /// The port the video RTP goes out of.
    pub fn port(&self) -> u16 {
        self.inner.socket.port()
    }

    /// The synchronisation source of the video stream.
    pub fn ssrc(&self) -> u32 {
        self.inner.ssrc
    }

    /// Record what the negotiation settled on.
    ///
    /// The payload type is the **peer's** own — a peer that put H.264
    /// on 97 has to have 97 echoed back, or the picture it sends is a
    /// picture this build cannot read.
    ///
    /// It has to be called before [`VideoSession::start`]: the sender
    /// builds its packetizer once, with the payload type of the moment
    /// it started.
    pub fn negotiate(&self, codec: VideoCodec, payload_type: u8) {
        *self.inner.codec.lock().expect("codec lock") = codec;
        self.inner
            .payload_type
            .store(payload_type, Ordering::Relaxed);
    }

    /// Where the video RTP goes.
    ///
    /// Until this is set the sender drops what it is given: there is
    /// no point putting a packet on the wire before the peer has
    /// answered and told us where it listens.
    ///
    /// # Errors
    ///
    /// An address that does not resolve.
    pub fn set_remote(&self, address: &str, port: u16) -> Result<(), VideoError> {
        let remote = resolve(address, port)?;
        *self.inner.remote.lock().expect("remote lock") = Some(remote);
        Ok(())
    }

    /// The parameter sets the peer sent in its SDP.
    ///
    /// RFC 6184 §8.2.2 lets a peer put the sequence parameter set and
    /// the picture parameter set in the offer or the answer instead of
    /// in the stream — and a peer that does that does not send them
    /// again in the stream. The decoder needs them before it can read
    /// a picture, so they are handed over here, in Annex B form: the
    /// NAL units with their start codes.
    ///
    /// It does not matter whether the receiver has started yet: the
    /// sets wait for it.
    pub fn set_parameter_sets(&self, sets: Vec<u8>) {
        *self
            .inner
            .parameter_sets
            .lock()
            .expect("parameter sets lock") = Some(sets);
    }

    /// Start the camera, the encoder and the sender.
    ///
    /// This opens the camera, which takes a moment, so it must **not**
    /// be called on the interface thread (§3, §6). The audio plane has
    /// the same rule, and the same reason: opening a device is a slow
    /// operation.
    ///
    /// A machine with no camera is **not** a failure of the call: the
    /// error says so, and the caller carries on with the audio.
    ///
    /// The transport starts even then: a machine with no camera still
    /// **receives** a picture, and the peer is not told anything about
    /// our camera — it keeps sending, and the picture is on the screen.
    ///
    /// # Errors
    ///
    /// A camera that would not open, or a codec that would not start.
    /// The first one does not stop the video: the transport is running
    /// when it is returned.
    pub fn start(&self) -> Result<(), VideoError> {
        let camera = match Camera::open(
            self.inner.config.source.as_deref(),
            self.inner.config.width,
            self.inner.config.height,
            self.inner.config.framerate,
        ) {
            Ok(camera) => Some(Arc::new(camera)),
            Err(e) => {
                // The reason is kept as well as returned: the session
                // is what the interface reads, and the interface wants
                // to say *why* there is no picture.
                let why = camera_problem(&e);
                *self.inner.problem.lock().expect("problem lock") = Some(why.clone());
                // The transport goes on without the camera: the
                // picture of the peer does not need one of ours.
                self.start_transport_with(None)?;
                return Err(VideoError::NoCamera(why));
            }
        };
        self.start_transport_with(camera)
    }

    /// Start the RTP without the camera.
    ///
    /// The transport is the part that matters to a peer: it is what
    /// carries the picture. A machine with no camera still **receives**
    /// one, and a test that wants to watch the video on its own does not
    /// want the camera mixed in — the frames go in through
    /// [`VideoSession::push_frame`] instead.
    ///
    /// # Errors
    ///
    /// A codec that would not start.
    pub fn start_transport(&self) -> Result<(), VideoError> {
        self.start_transport_with(None)
    }

    /// Start the RTP threads, with the camera they belong to.
    fn start_transport_with(&self, camera: Option<Arc<Camera>>) -> Result<(), VideoError> {
        {
            let running = self.inner.parts.lock().expect("parts lock");
            if running.is_some() {
                return Ok(());
            }
        }

        // The encoder is made for the picture the camera **gives**, not
        // for the one that was asked for: a camera that does not do
        // 480p gives 360p, and a codec made for another size refuses
        // every frame it is given.
        let (width, height) = camera
            .as_ref()
            .and_then(|camera| camera.size())
            .unwrap_or((self.inner.config.width, self.inner.config.height));

        let encoder = H264Encoder::new(
            width,
            height,
            self.inner.config.bitrate,
            self.inner.config.framerate,
        )
        .map_err(|e| VideoError::Codec(codec_problem(&e)))?;

        self.inner.stop.store(false, Ordering::Relaxed);

        let sender_camera = camera.clone();
        let sender_inner = Arc::clone(&self.inner);

        let sender = std::thread::Builder::new()
            .name("qsoftphone-video-send".to_string())
            .spawn(move || {
                sender_loop(sender_inner, sender_camera, encoder);
            })
            .map_err(|e| VideoError::Socket(e.to_string()))?;

        let receiver_inner = Arc::clone(&self.inner);

        let receiver = std::thread::Builder::new()
            .name("qsoftphone-video-receive".to_string())
            .spawn(move || {
                receiver_loop(receiver_inner);
            })
            .map_err(|e| VideoError::Socket(e.to_string()))?;

        self.inner.running.store(true, Ordering::Relaxed);
        if camera.is_some() {
            *self.inner.source.lock().expect("source lock") =
                Some(camera_name(&camera, &self.inner.config));
        }
        *self.inner.picture.lock().expect("picture lock") =
            camera.as_ref().and_then(|camera| camera.size());
        *self.inner.parts.lock().expect("parts lock") = Some(Running {
            _sender: sender,
            _receiver: receiver,
            camera,
        });
        Ok(())
    }

    /// Put a frame into the outbound queue.
    ///
    /// The **newest** frame wins: a frame that is still waiting when the
    /// next one arrives is dropped, because a picture that is late is
    /// not the call any more.
    ///
    /// This is how a frame that did not come from the camera gets on the
    /// wire — the sender thread takes whatever is here when its turn
    /// comes.
    pub fn push_frame(&self, frame: VideoFrame) {
        *self.inner.outbound.lock().expect("outbound lock") = Some(frame);
    }

    /// Stop everything and let go of the camera.
    ///
    /// The camera is a device of the machine: a program that holds it
    /// open keeps the other programs out.
    ///
    /// It does not wait for the threads: a thread that is in the middle
    /// of a frame is left to finish on its own, and the flag tells it
    /// to stop at the next frame boundary. Waiting here would block
    /// whoever called it, and the call ending is not worth a freeze.
    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        self.inner.running.store(false, Ordering::Relaxed);
        if let Some(parts) = self.inner.parts.lock().expect("parts lock").take() {
            if let Some(camera) = &parts.camera {
                camera.stop();
            }
        }
    }

    /// The newest frame the peer sent, if it is one we have not had
    /// yet.
    ///
    /// The interface asks for it once a frame; the session keeps the
    /// newest and hands it over, so a frame that is late is dropped
    /// rather than shown.
    pub fn take_frame(&self) -> Option<Arc<VideoFrame>> {
        self.inner.frame.lock().expect("frame lock").take()
    }

    /// What the video is doing.
    pub fn status(&self) -> VideoStatus {
        VideoStatus {
            codec: Some(*self.inner.codec.lock().expect("codec lock")),
            payload_type: self.inner.payload_type.load(Ordering::Relaxed),
            port: self.inner.socket.port(),
            remote: self
                .inner
                .remote
                .lock()
                .expect("remote lock")
                .map(|address| address.to_string()),
            running: self.inner.running.load(Ordering::Relaxed),
            source: self.inner.source.lock().expect("source lock").clone(),
            picture: *self.inner.picture.lock().expect("picture lock"),
            problem: self.inner.problem.lock().expect("problem lock").clone(),
            frames_sent: self.inner.frames_sent.load(Ordering::Relaxed),
            frames_received: self.inner.frames_received.load(Ordering::Relaxed),
            frames_lost: self.inner.frames_lost.load(Ordering::Relaxed),
        }
    }

    /// How long a frame of video is on the clock.
    ///
    /// The clock is 90 kHz (RFC 6184 §8.1), so a frame at 15 fps is
    /// 6000 units long.
    pub fn timestamp_step(framerate: u32) -> u32 {
        if framerate == 0 {
            return 0;
        }
        90_000 / framerate
    }

    /// How long the sender waits between frames.
    pub fn frame_period(framerate: u32) -> Duration {
        if framerate == 0 {
            return Duration::from_millis(66);
        }
        Duration::from_millis(u64::from(1000 / framerate))
    }

    /// How many frames there are between two keyframes.
    ///
    /// The keyframe period is [`KEYFRAME_PERIOD`]: a keyframe every two
    /// seconds, whatever the frame rate is. At 15 fps that is every
    /// thirtieth frame, at 30 fps every sixtieth.
    ///
    /// A frame rate of nothing is a frame rate that cannot be counted,
    /// and the answer is one frame: a keyframe every frame is a lot of
    /// keyframes, but it is never wrong.
    pub fn keyframe_interval(framerate: u32) -> u64 {
        let frames = KEYFRAME_PERIOD.as_millis() as u64 * u64::from(framerate) / 1000;
        frames.max(1)
    }
}

impl Drop for VideoSession {
    /// Let go of the camera — when the **last** handle goes.
    ///
    /// A session that is dropped without being stopped would leave the
    /// camera open and the two threads running for ever — and a camera
    /// that is held open keeps the other programs out of it.
    ///
    /// But the session is a handle, and a handle is copied: the call
    /// layer keeps one, the interface keeps another. Dropping one of
    /// them must not stop the call's video — the session belongs to the
    /// call, and only the last owner lets go of it.
    fn drop(&mut self) {
        if self.inner.handles.fetch_sub(1, Ordering::Relaxed) != 1 {
            // Another owner is still there: the session goes on.
            return;
        }
        self.inner.stop.store(true, Ordering::Relaxed);
        if let Ok(mut parts) = self.inner.parts.lock() {
            if let Some(parts) = parts.take() {
                if let Some(camera) = &parts.camera {
                    camera.stop();
                }
            }
        }
    }
}

/// The name of the camera the picture comes from.
///
/// The camera knows its own name — *HP TrueVision HD Camera* — and the
/// setting knows which one was asked for. The camera's own name is the
/// truth: it is the device that is actually open.
fn camera_name(camera: &Option<Arc<Camera>>, config: &VideoConfig) -> String {
    if let Some(camera) = camera {
        let name = camera.device_name();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    config
        .source
        .clone()
        .unwrap_or_else(|| "the first camera".to_string())
}

/// The thread that encodes the frames and puts them on the wire.
///
/// The frames come from the camera, when there is one. When there is
/// not, they come from the outbound queue — the sender takes whatever is
/// there when its turn comes.
fn sender_loop(inner: Arc<VideoInner>, camera: Option<Arc<Camera>>, mut encoder: H264Encoder) {
    let socket = inner.socket.shared();
    let payload_type = inner.payload_type.load(Ordering::Relaxed);
    let ssrc = inner.ssrc;
    let framerate = inner.config.framerate;

    let mut packetizer = new_packetizer(
        Instant::now(),
        VIDEO_MTU,
        payload_type,
        ssrc,
        Box::new(H264Payloader::default()),
        Box::new(new_random_sequencer()),
        90_000,
    );
    let step = VideoSession::timestamp_step(framerate);
    let period = VideoSession::frame_period(framerate);
    let keyframe_every = VideoSession::keyframe_interval(framerate);
    let mut due = Instant::now();
    // The number of frames since the last keyframe. The codec codes the
    // first frame of a stream as one, so the count starts there.
    let mut since_keyframe = keyframe_every;

    while !inner.stop.load(Ordering::Relaxed) {
        // The frame rate is the clock of the sender: the camera may
        // deliver faster than the call sends, and the extra frames are
        // dropped by the camera itself — a picture that is late is not
        // the call any more.
        let now = Instant::now();
        if now < due {
            std::thread::sleep(due - now);
        }
        due += period;
        if Instant::now() > due {
            // The machine was busy and the sender is behind. The next
            // frame is due now rather than in the past: a backlog of
            // frames is not a call anybody wants.
            due = Instant::now() + period;
        }
        if inner.stop.load(Ordering::Relaxed) {
            break;
        }

        let frame = match &camera {
            Some(camera) => camera.next_frame(period * 2),
            None => inner.outbound.lock().expect("outbound lock").take(),
        };
        let Some(frame) = frame else {
            // No frame in time: the camera is not delivering. The
            // stream goes on without one — a missing picture is not a
            // missing call.
            continue;
        };

        // The keyframe. The codec is asked for one every few seconds,
        // and the frame carries the parameter sets with it — so a peer
        // that joined the call late, or that lost a packet, is back in
        // the picture without anybody having to ask for it.
        if since_keyframe >= keyframe_every {
            encoder.force_keyframe();
            since_keyframe = 0;
        }

        let access_unit = match encoder.encode(&frame) {
            Ok(bytes) if !bytes.is_empty() => bytes,
            // An empty access unit is the rate control dropping the
            // frame. An empty packet on the wire is worse than no
            // packet at all.
            Ok(_) => continue,
            Err(e) => {
                debug!("the video encoder refused a frame: {e}");
                continue;
            }
        };
        since_keyframe += 1;

        let Some(target) = *inner.remote.lock().expect("remote lock") else {
            // The peer has not said where its video is yet.
            continue;
        };

        let packets = match packetizer.packetize(Instant::now(), &Bytes::from(access_unit), step) {
            Ok(packets) => packets,
            Err(e) => {
                warn!("the video frame could not be packetized: {e}");
                continue;
            }
        };

        for packet in packets {
            let bytes = match packet.marshal() {
                Ok(bytes) => bytes,
                Err(e) => {
                    warn!("the video packet could not be put on the wire: {e}");
                    break;
                }
            };
            if let Err(e) = socket.send_to(&bytes, target) {
                debug!("the video packet did not go out: {e}");
                break;
            }
        }
        inner.frames_sent.fetch_add(1, Ordering::Relaxed);
    }
}

/// The thread that takes the received packets apart.
fn receiver_loop(inner: Arc<VideoInner>) {
    let socket = inner.socket.shared();
    let _ = socket.set_read_timeout(Some(READ_TIMEOUT));
    let mut decoder = H264Decoder::new();
    let mut depacketizer = H264Packet::default();
    let mut buffer = vec![0u8; 2048];
    // The NAL units of the access unit being gathered, in Annex B form.
    let mut access_unit: Vec<u8> = Vec::new();
    let mut last_sequence: Option<u16> = None;
    // The parameter sets the peer sent in its SDP, taken out of the
    // session once and for all: they go in front of the first picture
    // and are not needed after that.
    let mut parameter_sets = inner
        .parameter_sets
        .lock()
        .expect("parameter sets lock")
        .take();

    while !inner.stop.load(Ordering::Relaxed) {
        let (length, _) = match socket.recv_from(&mut buffer) {
            Ok(result) => result,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => {
                debug!("the video socket had a problem: {e}");
                continue;
            }
        };
        if length < 12 {
            continue;
        }

        let mut cursor = Bytes::copy_from_slice(&buffer[..length]);
        let packet = match rtc::rtp::Packet::unmarshal(&mut cursor) {
            Ok(packet) => packet,
            Err(_) => continue,
        };

        // The holes in the peer's sequence numbers are the packets it
        // never sent. A picture that is torn is not a lost picture.
        if let Some(last) = last_sequence {
            let gap = packet
                .header
                .sequence_number
                .wrapping_sub(last)
                .wrapping_sub(1);
            if gap > 0 {
                inner.frames_lost.fetch_add(gap as usize, Ordering::Relaxed);
            }
        }
        last_sequence = Some(packet.header.sequence_number);

        // The depacketizer gives the NAL unit back in Annex B form: the
        // start code and the unit itself. A fragment that is not the
        // last one of its NAL unit comes back empty — the rest of it
        // is still on the way.
        let nalu = match depacketizer.depacketize(&packet.payload) {
            Ok(bytes) => bytes,
            Err(e) => {
                debug!("the video packet could not be taken apart: {e}");
                continue;
            }
        };
        if nalu.is_empty() {
            continue;
        }
        access_unit.extend_from_slice(&nalu);

        // The marker is on the **last** packet of the access unit for
        // video (RFC 6184 §5.1), so it is what says the frame is
        // complete. Until it arrives, the frame is only half here.
        if !packet.header.marker {
            continue;
        }

        // The parameter sets go in front of the first picture: a peer
        // that put them in its SDP has not sent them in the stream, and
        // the decoder cannot read a picture without them (RFC 6184
        // §8.2.2).
        let decoded = match parameter_sets.take() {
            Some(sets) => {
                let mut stream = sets;
                stream.extend_from_slice(&access_unit);
                decoder.decode(&stream)
            }
            None => decoder.decode(&access_unit),
        };
        if let Some(decoded) = decoded {
            *inner.frame.lock().expect("frame lock") = Some(Arc::new(decoded));
            inner.frames_received.fetch_add(1, Ordering::Relaxed);
        } else {
            debug!(
                "the picture of the peer did not decode: {} bytes of access unit",
                access_unit.len()
            );
        }
        access_unit.clear();
    }
}

/// The camera's own words, in a sentence.
///
/// The camera module has two reasons for a failure — there is no such
/// camera, or the camera would not open — and they are worth telling
/// apart: the first is a setting, the second is a device in use.
fn camera_problem(error: &CameraError) -> String {
    match error {
        CameraError::NoCamera(name) => format!("there is no camera by the name {name}"),
        CameraError::Backend(why) => why.clone(),
    }
}

/// The codec's own words, in a sentence.
///
/// The codec has one reason for a failure, and what it says about it
/// is worth more than anything this build could make up.
fn codec_problem(error: &H264Error) -> String {
    match error {
        H264Error::Codec(why) => why.clone(),
    }
}

/// Turn an address and a port into a socket address.
///
/// The address may be a name — `example.com` — which is resolved
/// here. The peer may sit behind a NAT, and then the name in its SDP
/// is the one that resolves to the public address.
fn resolve(address: &str, port: u16) -> Result<SocketAddr, VideoError> {
    use std::net::ToSocketAddrs;

    let host = address.trim().trim_start_matches('[').trim_end_matches(']');
    let target = format!("{host}:{port}");
    target
        .to_socket_addrs()
        .map_err(|e| VideoError::Socket(format!("{target} does not resolve: {e}")))?
        .next()
        .ok_or_else(|| VideoError::Socket(format!("{target} does not resolve")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_video_clock_is_ninety_kilohertz() {
        // RFC 6184 §8.1: a 90 kHz clock, whatever the frame rate is.
        assert_eq!(VideoCodec::H264.clock_rate(), 90_000);
        assert_eq!(VideoCodec::H264.rtpmap(), "H264/90000");
    }

    #[test]
    fn a_frame_at_fifteen_fps_is_six_thousand_units_long() {
        assert_eq!(VideoSession::timestamp_step(15), 6000);
        assert_eq!(VideoSession::timestamp_step(30), 3000);
        assert_eq!(VideoSession::timestamp_step(0), 0);
    }

    #[test]
    fn the_frame_period_is_the_frame_rate() {
        assert_eq!(VideoSession::frame_period(15), Duration::from_millis(66));
        assert_eq!(VideoSession::frame_period(25), Duration::from_millis(40));
    }

    #[test]
    fn the_keyframe_comes_every_two_seconds() {
        // At 15 fps a keyframe every thirtieth frame, at 30 fps every
        // sixtieth: two seconds either way.
        assert_eq!(VideoSession::keyframe_interval(15), 30);
        assert_eq!(VideoSession::keyframe_interval(30), 60);
        // A frame rate of nothing is a frame rate that cannot be
        // counted, and the answer is one frame.
        assert_eq!(VideoSession::keyframe_interval(0), 1);
    }

    #[test]
    fn the_h264_parameters_are_the_ones_the_sdp_offers() {
        // RFC 6184 §8.1: the packetization mode and the profile.
        let fmtp = VideoCodec::H264.fmtp().expect("the parameters");
        assert!(fmtp.contains("packetization-mode=1"));
        assert!(fmtp.contains("profile-level-id=42e01f"));
    }

    #[test]
    fn a_session_binds_a_port() {
        let session = VideoSession::new(VideoConfig::default()).expect("the session");
        assert_ne!(session.port(), 0, "the video port was not bound");
        let status = session.status();
        assert_eq!(status.port, session.port());
        assert!(!status.running, "the video started without being started");
        assert_eq!(status.frames_sent, 0);
    }

    #[test]
    fn the_status_of_a_video_that_is_off_says_so() {
        let session = VideoSession::new(VideoConfig::default()).expect("the session");
        assert_eq!(session.status().summary(), "Video: H264 — not started");
    }

    #[test]
    fn there_is_no_frame_before_one_arrives() {
        let session = VideoSession::new(VideoConfig::default()).expect("the session");
        assert!(session.take_frame().is_none());
    }
}
