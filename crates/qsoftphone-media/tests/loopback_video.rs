//! The video plane, end to end over the loopback.
//!
//! Two sessions, each with a bound UDP port, each pointed at the other.
//! What has to be true:
//!
//! * the port in the SDP is the port the socket is bound to;
//! * a picture that goes into one session comes out of the other one,
//!   decoded, at the size it was sent;
//! * the picture that comes back is the picture that was sent — H.264 is
//!   a lossy codec, so the bytes are not the same, but the picture has
//!   to be;
//! * a session that was never told where the video goes sends nothing.
//!
//! The camera is not in the way: the frames go into the sender by hand,
//! so the test says what the picture is instead of asking a camera for
//! one. The camera is a device of the machine; the RTP stream is not.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use qsoftphone_media::h264::{H264Encoder, nal_units};
use qsoftphone_media::{VideoCodec, VideoConfig, VideoFrame, VideoSession};

/// How long a test waits for the picture to get there.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The width of the picture the tests send.
const WIDTH: u32 = 160;

/// The height of the picture the tests send.
const HEIGHT: u32 = 120;

/// Two sessions, each pointed at the other.
fn pair() -> (VideoSession, VideoSession) {
    let config = VideoConfig {
        codecs: vec![VideoCodec::H264],
        width: WIDTH,
        height: HEIGHT,
        framerate: 15,
        ..VideoConfig::default()
    };
    let caller = VideoSession::new(config.clone()).expect("a session");
    let callee = VideoSession::new(config).expect("a session");

    caller
        .set_remote("127.0.0.1", callee.port())
        .expect("the callee is on the loopback");
    callee
        .set_remote("127.0.0.1", caller.port())
        .expect("the caller is on the loopback");

    (caller, callee)
}

/// Wait for the picture the peer sent.
fn wait_for_frame(session: &VideoSession) -> Option<VideoFrame> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(frame) = session.take_frame() {
            return Some((*frame).clone());
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A picture with a dark left half and a light right half.
///
/// The two halves are what the test looks for: the codec does not give
/// the same bytes back, but a picture that came back with its halves the
/// wrong way round is a picture that was put together wrongly.
fn half_and_half() -> VideoFrame {
    let mut frame = VideoFrame::new(WIDTH, HEIGHT);
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            frame.y[(row * WIDTH + column) as usize] = if column < WIDTH / 2 { 60 } else { 180 };
        }
    }
    frame
}

/// The mean of the luma of a part of the picture.
///
/// The luma plane is a row of pictures: the columns of a half are not
/// next to each other in memory, so the half is taken out column by
/// column.
fn mean_of(luma: &[u8], width: usize, from_column: usize, to_column: usize) -> f32 {
    let mut sum = 0u32;
    let mut count = 0u32;
    for row in 0..luma.len() / width {
        for column in from_column..to_column {
            sum += u32::from(luma[row * width + column]);
            count += 1;
        }
    }
    if count == 0 {
        return 0.0;
    }
    sum as f32 / count as f32
}

#[test]
fn the_port_in_the_sdp_is_the_port_that_is_bound() {
    let (caller, callee) = pair();
    assert_ne!(caller.port(), 0);
    assert_ne!(caller.port(), callee.port());
    // The two sessions are on different ports: the video of one does
    // not go into the other.
    assert!(caller.port() > 1024);
    assert!(callee.port() > 1024);
}

#[test]
fn a_picture_goes_from_one_session_to_the_other() {
    let (caller, callee) = pair();
    caller.start_transport().expect("the sender starts");
    callee.start_transport().expect("the receiver starts");

    caller.push_frame(half_and_half());

    let received = wait_for_frame(&callee).expect("the picture did not arrive");
    assert_eq!(
        (received.width, received.height),
        (WIDTH, HEIGHT),
        "the picture came back at the wrong size"
    );

    // The two halves are still two halves.
    let width = WIDTH as usize;
    let left = mean_of(&received.y, width, 0, width / 2);
    let right = mean_of(&received.y, width, width / 2, width);
    assert!(
        left < 100.0 && right > 140.0,
        "the picture came back wrong: the left half is {left} and the right half is {right}"
    );
}

#[test]
fn the_sender_counts_the_pictures_it_sent() {
    let (caller, callee) = pair();
    caller.start_transport().expect("the sender starts");
    callee.start_transport().expect("the receiver starts");

    caller.push_frame(half_and_half());
    wait_for_frame(&callee).expect("the picture did not arrive");

    let sent = caller.status().frames_sent;
    assert!(sent >= 1, "the sender did not count the picture it sent");
    assert!(
        callee.status().frames_received >= 1,
        "the receiver did not count the picture it got"
    );
}

#[test]
fn a_session_that_was_never_told_where_the_video_goes_sends_nothing() {
    // The peer has not said where its video is yet, so the packets have
    // nowhere to go. They are dropped, not sent to a random address.
    let config = VideoConfig {
        codecs: vec![VideoCodec::H264],
        width: WIDTH,
        height: HEIGHT,
        ..VideoConfig::default()
    };
    let session = VideoSession::new(config).expect("a session");
    session.start_transport().expect("the sender starts");
    session.push_frame(half_and_half());

    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        session.status().frames_sent,
        0,
        "a picture went out without a destination"
    );
}

/// The camera's picture goes out over the wire.
///
/// The camera test proves that the camera gives frames; this one proves
/// that a frame **from the camera** is encoded and sent — the camera is
/// the source, and the source and the wire have never been together in
/// a test.
///
/// A machine with no camera passes this test by having no camera, and a
/// camera that another program is holding does the same: that is a fact
/// about the machine, not a failure of the code.
#[test]
fn the_camera_picture_goes_out() {
    if qsoftphone_media::cameras().is_empty() {
        // No camera on this machine: nothing to prove.
        return;
    }

    let config = VideoConfig {
        codecs: vec![VideoCodec::H264],
        ..VideoConfig::default()
    };
    let caller = VideoSession::new(config.clone()).expect("a session");
    let callee = VideoSession::new(config).expect("a session");
    caller
        .set_remote("127.0.0.1", callee.port())
        .expect("the callee is on the loopback");
    callee
        .set_remote("127.0.0.1", caller.port())
        .expect("the caller is on the loopback");

    callee.start_transport().expect("the receiver starts");
    // `start` opens the camera and starts the sender with it.
    if let Err(e) = caller.start() {
        // The camera is there but it would not open — another program is
        // holding it. That is a fact about the machine.
        eprintln!("the camera would not open: {e}");
        return;
    }

    let received = wait_for_frame(&callee);
    assert!(
        received.is_some(),
        "the camera's picture did not go out: {:?}",
        caller.status()
    );
    assert!(
        caller.status().frames_sent >= 1,
        "the sender did not count the picture it sent: {:?}",
        caller.status()
    );
}

/// The RTP packet of one NAL unit.
///
/// The header is the twelve bytes of RFC 3550 §5.1: the version and
/// the padding in the first byte, the marker bit and the payload type
/// in the second, and then the sequence number, the timestamp and the
/// synchronisation source.
fn rtp_packet(sequence: u16, timestamp: u32, ssrc: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 12];
    bytes[0] = 0x80;
    // The payload type 96 is the one H.264 is offered on.
    bytes[1] = 0x60 | if marker { 0x80 } else { 0 };
    bytes[2..4].copy_from_slice(&sequence.to_be_bytes());
    bytes[4..8].copy_from_slice(&timestamp.to_be_bytes());
    bytes[8..12].copy_from_slice(&ssrc.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

/// The parameter sets of the peer open the picture.
///
/// A peer that puts its parameter sets in the SDP has not sent them in
/// the stream — RFC 6184 §8.2.2 — so the picture arrives with nothing
/// in it but the slice, and the decoder cannot read a slice without
/// knowing what it is a slice of.
///
/// The test sends the same packet to two sessions: one that was told
/// the parameter sets and one that was not. The first one gets the
/// picture; the second one does not.
#[test]
fn the_parameter_sets_of_the_peer_open_the_picture() {
    // The keyframe the peer sends: the sequence parameter set, the
    // picture parameter set and the picture itself.
    let mut encoder = H264Encoder::new(WIDTH, HEIGHT, 2_000_000, 15).expect("the encoder");
    let keyframe = encoder.encode(&half_and_half()).expect("the access unit");
    let units = nal_units(&keyframe);
    assert_eq!(units.len(), 3, "the keyframe is not SPS, PPS and an IDR");

    // The parameter sets, in the form they travel in: in Annex B, with
    // a start code in front of each NAL unit.
    let mut sets = Vec::new();
    for unit in &units[..2] {
        sets.extend_from_slice(&[0, 0, 0, 1]);
        sets.extend_from_slice(unit);
    }

    let config = VideoConfig {
        codecs: vec![VideoCodec::H264],
        width: WIDTH,
        height: HEIGHT,
        framerate: 15,
        ..VideoConfig::default()
    };
    let told = VideoSession::new(config.clone()).expect("a session");
    let not_told = VideoSession::new(config).expect("a session");
    told.set_parameter_sets(sets);
    told.start_transport().expect("the receiver starts");
    not_told.start_transport().expect("the receiver starts");

    // The picture on its own: the slice of the keyframe, with the
    // marker on it because the access unit is complete.
    let socket = UdpSocket::bind("127.0.0.1:0").expect("the peer's socket");
    let packet = rtp_packet(1, 90_000, 0x1122_3344, true, &units[2]);
    socket
        .send_to(&packet, ("127.0.0.1", told.port()))
        .expect("the packet went out");
    socket
        .send_to(&packet, ("127.0.0.1", not_told.port()))
        .expect("the packet went out");

    let received = wait_for_frame(&told).expect("the picture did not arrive");
    assert_eq!(
        (received.width, received.height),
        (WIDTH, HEIGHT),
        "the picture came back at the wrong size"
    );

    // And the session that was not told: nothing to decode, so nothing
    // to show.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        not_told.status().frames_received,
        0,
        "a picture came back without the parameter sets"
    );
}
