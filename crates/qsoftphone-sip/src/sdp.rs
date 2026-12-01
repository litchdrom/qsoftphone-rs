//! The SDP offer/answer and the DTMF encoding.
//!
//! ## The offer and the answer
//!
//! RFC 3264 §6: the answer may only name media formats the offer
//! listed. An answer that names a format the peer did **not** offer is
//! invalid, and the peer is entitled to tear the call down — Asterisk
//! does exactly that, with a BYE right after the `200 OK`.
//!
//! So the answer is built from the offer. The codecs this build
//! speaks are looked for in what the peer offered, and the peer's own
//! payload type is echoed back: a peer that offers only G.711 A-law
//! gets G.711 A-law back, not G.711 µ-law.
//!
//! ## The port is real
//!
//! M2 advertised a port that was not bound. M4 does not: the media
//! crate binds a UDP socket before the offer is built, and the port
//! that socket got is the port the SDP names. A port that is named
//! but not bound is a port the peer's audio disappears into.
//!
//! ## The video
//!
//! The video is a **second stream** beside the audio: a second
//! socket, a second port, a second `m=` line. RFC 6184 §8.1 puts
//! H.264 on the 90 kHz clock, whatever the frame rate is — the
//! frame rate is how often the frames come, not the clock they are
//! counted on.
//!
//! The picture is never worth the call. An offer with no video, or
//! an answer to one, leaves the audio exactly as it was: RFC 3264
//! §6 makes the port of zero the polite way of saying "no", and a
//! call must not be lost because the two ends could not agree on a
//! picture.
//!
//! ## DTMF
//!
//! RFC 2833 puts the digits in the RTP stream, which needs the media
//! plane. The signalling-only way to send a digit is an `INFO` request
//! with an `application/dtmf-relay` body (RFC 4733 §3). That is what
//! M2 uses; M4 may switch to RFC 2833.
//!
//! The offer deliberately does **not** list `telephone-event`: the
//! peer would then send the digits into a stream nobody reads.
//! Without it the peer falls back to RFC 4733, which is what this
//! build can receive.

use qsoftphone_media::{Codec, VideoCodec};

/// The `Content-Type` of a DTMF relay body.
pub const DTMF_RELAY_CONTENT_TYPE: &str = "application/dtmf-relay";

/// The static payload types, for an offer that omits the rtpmap.
const STATIC_FORMATS: &[(u8, &str, u32)] = &[
    (0, "PCMU", 8000),
    (3, "GSM", 8000),
    (4, "G723", 8000),
    (8, "PCMA", 8000),
    (9, "G722", 8000),
    (18, "G729", 8000),
];

/// The clock rate assumed when a peer does not say.
///
/// Every codec this build speaks runs on an 8 kHz RTP clock, G.722
/// included — RFC 3551 §4.5.2.
const DEFAULT_CLOCK_RATE: u32 = 8000;

/// One media format from an SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFormat {
    /// The payload type number.
    pub payload_type: u8,
    /// The encoding name — `PCMU`, `PCMA`, ...
    pub encoding: String,
    /// The clock rate — 8000 for G.711.
    pub clock_rate: u32,
    /// The number of channels, when the peer said one.
    ///
    /// It matters for Opus: RFC 7587 §4.1 fixes it at two — the rtpmap
    /// is `opus/48000/2` whatever the stream carries — and an answer
    /// that drops the number says something different from the offer.
    pub channels: Option<u16>,
}

/// The media part of an SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaDescription {
    /// The port the `m=` line names.
    ///
    /// Zero means the peer does not want any media: RFC 3264 §6, the
    /// polite way of saying "no".
    pub port: u16,
    /// The address the RTP comes from — the `c=` line.
    pub address: Option<String>,
    /// The formats the `m=` line lists, in order.
    pub formats: Vec<MediaFormat>,
}

/// The video part of an SDP.
///
/// The video is a **second stream** beside the audio: a second
/// socket, a second port, a second `m=` line. The peer reads two of
/// them out of the offer and answers with two — or with one, if it
/// does not want the picture (RFC 3264 §6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoDescription {
    /// The port the `m=video` line names. Zero means the peer does
    /// not want video (RFC 3264 §6).
    pub port: u16,
    /// The address the video RTP comes from — the `c=` line.
    pub address: Option<String>,
    /// The payload type the video is on.
    pub payload_type: u8,
    /// The encoding name — `H264`.
    pub encoding: String,
    /// The parameter sets the peer put in its SDP.
    ///
    /// RFC 6184 §8.2.2: the sequence parameter set and the picture
    /// parameter set, base64 encoded and separated by a comma. A peer
    /// that sends them this way has not sent them in the stream, so
    /// the decoder is told about them here.
    pub parameter_sets: Option<String>,
}

/// What the peer's answer settled on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The codec the peer chose.
    pub codec: Codec,
    /// The payload type the peer put it on.
    ///
    /// A peer may put G.711 on a dynamic number, and then this is the
    /// number that has to be used — not the static one.
    pub payload_type: u8,
    /// The address the peer's RTP comes from.
    pub address: String,
    /// The port the peer's RTP comes from.
    pub port: u16,
}

/// The direction of a media stream (RFC 3264 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Both ways: `a=sendrecv`.
    SendRecv,
    /// We send, we do not receive: `a=sendonly`.
    ///
    /// This is a **hold**. The peer answers `a=recvonly` and stops
    /// sending, so the far end goes quiet — which is what the user
    /// hears when the other leg of an attended transfer is ringing.
    SendOnly,
    /// Nothing at all: `a=inactive`.
    Inactive,
}

impl Direction {
    /// The `a=` line for this direction.
    pub fn as_attribute(self) -> &'static str {
        match self {
            Direction::SendRecv => "a=sendrecv",
            Direction::SendOnly => "a=sendonly",
            Direction::Inactive => "a=inactive",
        }
    }
}

/// The offer: one audio stream with the codecs this build speaks.
///
/// `address` is the `c=` line — the host the peer should send RTP to.
/// `port` is the port the media socket is bound to.
///
/// The rtpmap of each codec comes from the codec itself, so G.722 is
/// named `G722/8000` — the 8 kHz clock of RFC 3551 §4.5.2, not the
/// 16 kHz of the audio.
pub fn offer_sdp(address: &str, port: u16, session_id: u64, codecs: &[Codec]) -> Vec<u8> {
    offer_sdp_with_direction(address, port, session_id, codecs, Direction::SendRecv)
}

/// The offer, with the direction the stream should have.
///
/// The direction is what a **hold** is: the offer of a hold says
/// `a=sendonly`, and the peer answers `a=recvonly` and stops sending.
pub fn offer_sdp_with_direction(
    address: &str,
    port: u16,
    session_id: u64,
    codecs: &[Codec],
    direction: Direction,
) -> Vec<u8> {
    let payload_types: Vec<String> = codecs
        .iter()
        .map(|codec| codec.payload_type().to_string())
        .collect();
    let rtpmaps: String = codecs
        .iter()
        .map(|codec| format!("a=rtpmap:{} {}\r\n", codec.payload_type(), codec.rtpmap()))
        .collect();
    // The `a=fmtp` line carries the codec's own parameters. Only Opus
    // has any: the smallest frame it will take, whether it hides a
    // copy of the last frame inside the next one, and how many
    // channels it sends. RFC 7587 §7.
    let fmtps: String = codecs
        .iter()
        .filter_map(|codec| {
            codec
                .fmtp()
                .map(|parameters| format!("a=fmtp:{} {}\r\n", codec.payload_type(), parameters))
        })
        .collect();

    let sdp = format!(
        "v=0\r\n\
         o=- {session_id} {session_id} IN IP4 {address}\r\n\
         s=-\r\n\
         c=IN IP4 {address}\r\n\
         t=0 0\r\n\
         m=audio {port} RTP/AVP {payload_types}\r\n\
         {rtpmaps}\
         {fmtps}\
         a=ptime:20\r\n\
         {direction}\r\n",
        payload_types = payload_types.join(" "),
        direction = direction.as_attribute(),
    );
    sdp.into_bytes()
}

/// The offer of **one** format, with the direction the stream should
/// have.
///
/// A hold must not change the format: the stream that was negotiated
/// stays, and only the direction changes (RFC 3264 §5, §6). The
/// payload type is the one that was **negotiated** and not the codec's
/// own default — a peer may put G.711 on a dynamic type of its own.
pub fn offer_sdp_one_format(
    address: &str,
    port: u16,
    session_id: u64,
    codec: Codec,
    payload_type: u8,
    direction: Direction,
) -> Vec<u8> {
    let fmtp = codec
        .fmtp()
        .map(|parameters| format!("a=fmtp:{payload_type} {parameters}\r\n"))
        .unwrap_or_default();
    let sdp = format!(
        "v=0\r\n\
         o=- {session_id} {session_id} IN IP4 {address}\r\n\
         s=-\r\n\
         c=IN IP4 {address}\r\n\
         t=0 0\r\n\
         m=audio {port} RTP/AVP {payload_type}\r\n\
         a=rtpmap:{payload_type} {rtpmap}\r\n\
         {fmtp}\
         a=ptime:20\r\n\
         {direction}\r\n",
        rtpmap = codec.rtpmap(),
        direction = direction.as_attribute(),
    );
    sdp.into_bytes()
}

/// The offer, with a video stream beside the audio one.
///
/// The video is a **second stream**: a second port, a second `m=`
/// line, a second set of attributes. The peer reads two `m=` lines
/// out of the offer and answers with two — or with one, if it does
/// not want the picture (RFC 3264 §6).
///
/// The video port is the one the video socket is bound to, for the
/// same reason the audio port is: a port that is named but not bound
/// is a port the peer's video disappears into.
///
/// The video clock is **90 kHz**, whatever the frame rate is (RFC
/// 6184 §8.1): the frame rate is how often the frames come, not the
/// clock they are counted on.
///
/// With no video codec to offer there is no video line at all — an
/// `m=video` line without a format in it is not an offer, it is a
/// line some parsers reject.
pub fn offer_sdp_with_video(
    address: &str,
    port: u16,
    video_port: u16,
    session_id: u64,
    codecs: &[Codec],
    video_codecs: &[VideoCodec],
) -> Vec<u8> {
    // The audio part is the offer this build has always made — the
    // bytes of it must not move, or the audio stops working.
    let mut offer =
        offer_sdp_with_direction(address, port, session_id, codecs, Direction::SendRecv);
    if let Some(video) = video_media(video_port, video_codecs) {
        offer.extend_from_slice(video.as_bytes());
    }
    offer
}

/// The `m=video` section of an offer.
///
/// `None` when there is no codec to offer: a video line without a
/// format in it is not an offer.
fn video_media(video_port: u16, video_codecs: &[VideoCodec]) -> Option<String> {
    let mut payload_types: Vec<u8> = Vec::new();
    let mut attributes = String::new();

    for codec in video_codecs {
        let payload_type = codec.payload_type();
        // The same codec twice would put the same number on the line
        // twice, and a payload type may only be listed once.
        if payload_types.contains(&payload_type) {
            continue;
        }
        payload_types.push(payload_type);
        attributes.push_str(&format!("a=rtpmap:{payload_type} {}\r\n", codec.rtpmap()));
        // The parameters are the codec's own — RFC 6184 §8.1 wants
        // the packetization mode and the profile the encoder makes.
        if let Some(parameters) = codec.fmtp() {
            attributes.push_str(&format!("a=fmtp:{payload_type} {parameters}\r\n"));
        }
    }

    if payload_types.is_empty() {
        return None;
    }

    let payload_types: Vec<String> = payload_types
        .iter()
        .map(|payload_type| payload_type.to_string())
        .collect();
    Some(format!(
        "m=video {video_port} RTP/AVP {}\r\n{attributes}",
        payload_types.join(" ")
    ))
}

/// The answer to an offer.
///
/// The codec is one the offer listed — RFC 3264 §6. When this build
/// speaks none of them the stream is rejected with `m=audio 0`, which
/// is the polite way of saying "no media"; the call itself stays up.
pub fn answer_sdp(
    offer: &[u8],
    address: &str,
    port: u16,
    session_id: u64,
    codecs: &[Codec],
) -> Vec<u8> {
    let media = match choose_format(offer, codecs) {
        Some(format) => {
            // The parameters of the codec we are answering with. The
            // peer's own format is echoed back — RFC 3264 §6 — but the
            // parameters are ours: they say how *our* encoder behaves.
            let fmtp = Codec::from_payload_type(format.payload_type, Some(&format.encoding))
                .and_then(|codec| codec.fmtp())
                .map(|parameters| format!("a=fmtp:{} {}\r\n", format.payload_type, parameters))
                .unwrap_or_default();
            format!(
                "m=audio {port} RTP/AVP {pt}\r\n\
                 a=rtpmap:{pt} {encoding}/{clock}{channels}\r\n\
                 {fmtp}\
                 a=ptime:20\r\n\
                 a=sendrecv\r\n",
                pt = format.payload_type,
                encoding = format.encoding,
                clock = format.clock_rate,
                // The number of channels is echoed back: an answer that
                // drops it says something different from the offer, and
                // RFC 7587 §4.1 fixes Opus at two.
                channels = format
                    .channels
                    .map(|count| format!("/{count}"))
                    .unwrap_or_default(),
            )
        }
        None => "m=audio 0 RTP/AVP 0\r\n".to_string(),
    };

    let sdp = format!(
        "v=0\r\n\
         o=- {session_id} {session_id} IN IP4 {address}\r\n\
         s=-\r\n\
         c=IN IP4 {address}\r\n\
         t=0 0\r\n\
         {media}"
    );
    sdp.into_bytes()
}

/// The answer to an offer that carried video.
///
/// When the peer's offer has no video, or the video is not one this
/// build speaks, the answer is **audio only**: the video `m=` line
/// is dropped and the audio stays up. A call must not be lost
/// because the two ends could not agree on a picture (RFC 3264 §6 —
/// a port of zero is the polite way of saying "no").
///
/// The video port in the answer is **our** port, the one the video
/// socket is bound to: the peer reads it out of the answer and sends
/// its picture there. The port the peer wants us to send to is the
/// one it named in its own offer, and [`parse_video`] reads it.
///
/// The session id of the answer is the one the offer used — RFC 4566
/// §5.2 only asks for a number that identifies the session, and the
/// offer is the one thing the two ends have in common.
pub fn answer_sdp_with_video(
    address: &str,
    port: u16,
    video_port: u16,
    offer: &[u8],
    codecs: &[Codec],
    video_codecs: &[VideoCodec],
) -> Vec<u8> {
    // The audio part is the answer this build has always made: the
    // bytes of it must not move, or the audio stops working.
    let mut answer = answer_sdp(offer, address, port, offer_session_id(offer), codecs);
    if let Some(video) = video_answer(offer, video_port, video_codecs) {
        answer.extend_from_slice(video.as_bytes());
    }
    answer
}

/// The `m=video` section of an answer.
///
/// `None` when there is nothing to answer with: the peer offered no
/// video, or the video it offered is not one this build speaks. The
/// audio of the call goes on either way.
fn video_answer(offer: &[u8], video_port: u16, video_codecs: &[VideoCodec]) -> Option<String> {
    let stream = parse_video_stream(offer)?;
    // A port of zero says the peer does not want any video.
    if stream.port == 0 {
        return None;
    }

    // Our own preference decides which codec is used, and the
    // peer's own payload type comes back — RFC 3264 §6. A peer that
    // put H.264 on 97 has to have 97 echoed back, or the picture it
    // sends is a picture we cannot read.
    for wanted in video_codecs {
        let Some(video_format) = stream
            .formats
            .iter()
            .find(|candidate| candidate.encoding.eq_ignore_ascii_case(wanted.name()))
        else {
            continue;
        };
        let payload_type = video_format.payload_type;
        // The parameters are ours: they say how *our* encoder
        // behaves (RFC 6184 §8.1).
        let fmtp = wanted
            .fmtp()
            .map(|parameters| format!("a=fmtp:{payload_type} {parameters}\r\n"))
            .unwrap_or_default();
        return Some(format!(
            "m=video {video_port} RTP/AVP {payload_type}\r\n\
             a=rtpmap:{payload_type} {}\r\n\
             {fmtp}",
            wanted.rtpmap()
        ));
    }

    None
}

/// The session id of an offer.
///
/// The answer echoes it: RFC 4566 §5.2 asks for a number that
/// identifies the session, and the offer is the one thing the two
/// ends have in common. An offer without an `o=` line gets zero.
fn offer_session_id(offer: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(offer);
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("o=") else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let _username = fields.next();
        return fields
            .next()
            .and_then(|session_id| session_id.parse::<u64>().ok())
            .unwrap_or(0);
    }
    0
}

/// The media part of an SDP.
///
/// The `c=` line may be at the session level or at the media level,
/// and the media level wins — RFC 4566 §5.7. Both are looked at.
pub fn parse_media(body: &[u8]) -> Option<MediaDescription> {
    let text = String::from_utf8_lossy(body);

    let mut session_address: Option<String> = None;
    let mut media_address: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut payload_types: Vec<u8> = Vec::new();
    let mut rtpmaps: Vec<(u8, String, u32, Option<u16>)> = Vec::new();
    let mut in_audio = false;
    let mut seen_media = false;

    for line in text.lines() {
        let line = line.trim_end_matches('\r');

        if let Some(rest) = line.strip_prefix("m=") {
            seen_media = true;
            in_audio = rest.starts_with("audio ");
            if in_audio {
                let mut parts = rest["audio ".len()..].split_whitespace();
                port = parts.next().and_then(|p| p.parse::<u16>().ok());
                let _protocol = parts.next();
                for payload_type in parts {
                    if let Ok(number) = payload_type.parse::<u8>() {
                        payload_types.push(number);
                    }
                }
            }
            continue;
        }

        if !seen_media {
            // The session level: the `c=` line applies to every
            // media description unless one overrides it.
            if let Some(rest) = line.strip_prefix("c=") {
                if session_address.is_none() {
                    session_address = connection_address(rest);
                }
            }
            continue;
        }

        if !in_audio {
            // A different media type — a video stream, say. Its
            // attributes are not ours.
            continue;
        }

        if let Some(rest) = line.strip_prefix("c=") {
            if let Some(address) = connection_address(rest) {
                media_address = Some(address);
            }
        } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            // a=rtpmap:<pt> <encoding>/<clock>[/<channels>]
            let Some((payload_type, parameters)) = rest.split_once(' ') else {
                continue;
            };
            let Ok(payload_type) = payload_type.trim().parse::<u8>() else {
                continue;
            };
            let mut fields = parameters.trim().split('/');
            let encoding = fields.next().unwrap_or_default().to_string();
            let clock_rate = fields
                .next()
                .and_then(|rate| rate.parse::<u32>().ok())
                .unwrap_or(DEFAULT_CLOCK_RATE);
            // The number of channels, when the peer named one. Opus
            // always does — RFC 7587 §4.1 — and the answer has to
            // echo it back.
            let channels = fields.next().and_then(|count| count.parse::<u16>().ok());
            rtpmaps.push((payload_type, encoding, clock_rate, channels));
        }
    }

    if !seen_media {
        return None;
    }

    let formats = payload_types
        .into_iter()
        .map(
            |payload_type| match rtpmaps.iter().find(|(pt, _, _, _)| *pt == payload_type) {
                Some((_, encoding, clock_rate, channels)) => MediaFormat {
                    payload_type,
                    encoding: encoding.clone(),
                    clock_rate: *clock_rate,
                    channels: *channels,
                },
                None => {
                    let (encoding, clock_rate) = STATIC_FORMATS
                        .iter()
                        .find(|(pt, _, _)| *pt == payload_type)
                        .map(|(_, encoding, clock_rate)| (*encoding, *clock_rate))
                        .unwrap_or(("unknown", DEFAULT_CLOCK_RATE));
                    MediaFormat {
                        payload_type,
                        encoding: encoding.to_string(),
                        clock_rate,
                        channels: None,
                    }
                }
            },
        )
        .collect();

    Some(MediaDescription {
        port: port.unwrap_or(0),
        address: media_address.or(session_address),
        formats,
    })
}

/// The video part of a peer's offer or answer, if it has one.
///
/// The `c=` line of the session applies to the video stream as well:
/// RFC 4566 §5.7 says a media level `c=` overrides it, and both are
/// looked at. A peer that sends its video from another host than the
/// one it describes in the session part is not rare.
///
/// A video stream with a port of zero is **no** video: RFC 3264 §6
/// makes the port of zero the polite way of saying "no", and a
/// sender that opens a stream to port zero sends its picture into
/// the void.
pub fn parse_video(body: &[u8]) -> Option<VideoDescription> {
    let stream = parse_video_stream(body)?;
    if stream.port == 0 {
        return None;
    }
    // The first format of the line is the one the peer prefers —
    // RFC 3264 §6.1 asks the answerer to keep the order — and the
    // answer carries exactly one format anyway.
    let video_format = stream.formats.first()?;
    Some(VideoDescription {
        port: stream.port,
        address: stream.address,
        payload_type: video_format.payload_type,
        encoding: video_format.encoding.clone(),
        parameter_sets: video_format.parameter_sets.clone(),
    })
}

/// The `sprop-parameter-sets` of an `a=fmtp` line, if it has one.
///
/// RFC 6184 §8.2.2: the sequence parameter set and the picture
/// parameter set, base64 encoded and separated by a comma. The
/// parameters of a line are separated by semicolons, and the first one
/// that is not a parameter is ignored.
fn sprop_parameter_sets(parameters: &str) -> Option<String> {
    parameters.split(';').find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        if !name.trim().eq_ignore_ascii_case("sprop-parameter-sets") {
            return None;
        }
        let value = value.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    })
}

/// Whether the SDP carries a video stream the peer is willing to use.
///
/// A peer that wrote `m=video 0` is saying no (RFC 3264 §6), and
/// that is no video either.
pub fn has_video(body: &[u8]) -> bool {
    parse_video(body).is_some()
}

/// The video stream of an SDP, while it is being read.
struct VideoStream {
    /// The port the `m=video` line names.
    port: u16,
    /// The address the video RTP comes from.
    address: Option<String>,
    /// The formats the `m=video` line lists, in order.
    formats: Vec<VideoFormat>,
}

/// One video format from an SDP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFormat {
    /// The payload type number.
    pub payload_type: u8,
    /// The encoding name — `H264`.
    pub encoding: String,
    /// The parameter sets the peer put in its SDP.
    ///
    /// RFC 6184 §8.2.2 — see [`VideoDescription::parameter_sets`].
    pub parameter_sets: Option<String>,
}

/// The video stream of an SDP.
///
/// The session level `c=` line applies to it — RFC 4566 §5.7 — and a
/// media level one overrides it.
///
/// `None` when the SDP has no video stream at all.
fn parse_video_stream(body: &[u8]) -> Option<VideoStream> {
    let text = String::from_utf8_lossy(body);

    let mut session_address: Option<String> = None;
    let mut media_address: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut payload_types: Vec<u8> = Vec::new();
    let mut rtpmaps: Vec<(u8, String)> = Vec::new();
    let mut fmtps: Vec<(u8, String)> = Vec::new();
    let mut in_video = false;
    let mut seen_media = false;

    for line in text.lines() {
        let line = line.trim_end_matches('\r');

        if let Some(rest) = line.strip_prefix("m=") {
            seen_media = true;
            in_video = rest.starts_with("video ");
            if in_video {
                let mut parts = rest["video ".len()..].split_whitespace();
                // The port may carry the number of the ports that
                // follow it — RFC 4566 §5.14 — and the first one is
                // the one the RTP comes to.
                port = parts
                    .next()
                    .and_then(|value| value.split('/').next())
                    .and_then(|value| value.parse::<u16>().ok());
                let _protocol = parts.next();
                for payload_type in parts {
                    if let Ok(number) = payload_type.parse::<u8>() {
                        payload_types.push(number);
                    }
                }
            }
            continue;
        }

        if !seen_media {
            // The session level: the `c=` line applies to every
            // media description unless one overrides it.
            if let Some(rest) = line.strip_prefix("c=") {
                if session_address.is_none() {
                    session_address = connection_address(rest);
                }
            }
            continue;
        }

        if !in_video {
            // A different media type — the audio stream, say. Its
            // attributes are not ours.
            continue;
        }

        if let Some(rest) = line.strip_prefix("c=") {
            if let Some(address) = connection_address(rest) {
                media_address = Some(address);
            }
        } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            // a=rtpmap:<pt> <encoding>/<clock>
            let Some((payload_type, parameters)) = rest.split_once(' ') else {
                continue;
            };
            let Ok(payload_type) = payload_type.trim().parse::<u8>() else {
                continue;
            };
            let encoding = parameters
                .trim()
                .split('/')
                .next()
                .unwrap_or_default()
                .to_string();
            rtpmaps.push((payload_type, encoding));
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            // a=fmtp:<pt> <parameters>
            //
            // The parameters of the format: the packetization mode and
            // the profile for H.264, and the parameter sets the peer
            // did not put in the stream (RFC 6184 §8.2.2).
            let Some((payload_type, parameters)) = rest.split_once(' ') else {
                continue;
            };
            let Ok(payload_type) = payload_type.trim().parse::<u8>() else {
                continue;
            };
            fmtps.push((payload_type, parameters.trim().to_string()));
        }
    }

    // No `m=video` line, or one without a port we can read.
    let port = port?;

    let formats = payload_types
        .into_iter()
        .map(|payload_type| {
            // A format without an rtpmap is looked up in the static
            // table of RFC 3551 §8.1 — and H.264 is not in it, so a
            // video format without an rtpmap is one we do not speak.
            let encoding = rtpmaps
                .iter()
                .find(|(pt, _)| *pt == payload_type)
                .map(|(_, encoding)| encoding.clone())
                .unwrap_or_else(|| "unknown".to_string());
            // The parameters of the format, and with them the
            // parameter sets the peer sent out of band.
            let parameter_sets = fmtps
                .iter()
                .find(|(pt, _)| *pt == payload_type)
                .and_then(|(_, parameters)| sprop_parameter_sets(parameters));
            VideoFormat {
                payload_type,
                encoding,
                parameter_sets,
            }
        })
        .collect();

    Some(VideoStream {
        port,
        address: media_address.or(session_address),
        formats,
    })
}

/// The address of a `c=` line.
///
/// The line is `c=<nettype> <addrtype> <address>`; a peer may add
/// more fields after the address, and a multicast address comes with
/// a TTL.
fn connection_address(rest: &str) -> Option<String> {
    let address = rest.split_whitespace().nth(2)?;
    if address.is_empty() {
        None
    } else {
        Some(address.to_string())
    }
}

/// The audio formats an offer lists.
///
/// The payload types come from the `m=audio` line, and their names
/// from the `a=rtpmap` lines. A payload type without an rtpmap is
/// looked up in the static table.
pub fn offered_formats(offer: &[u8]) -> Vec<MediaFormat> {
    parse_media(offer)
        .map(|media| media.formats)
        .unwrap_or_default()
}

/// The format to answer with.
///
/// The first codec this build speaks that the offer listed, with the
/// peer's own payload type. `None` when the offer and this build have
/// nothing in common.
pub fn choose_format(offer: &[u8], codecs: &[Codec]) -> Option<MediaFormat> {
    let formats = offered_formats(offer);
    for wanted in codecs {
        if let Some(format) = formats
            .iter()
            .find(|format| format.encoding.eq_ignore_ascii_case(wanted.name()))
        {
            return Some(format.clone());
        }
    }
    None
}

/// The video format to answer with.
///
/// The first video codec this build speaks that the offer listed, with
/// the peer's own payload type. `None` when the offer and this build
/// have nothing in common — and then the answer carries no video at
/// all, which is the polite way of saying no (RFC 3264 §6).
pub fn choose_video_format(offer: &[u8], codecs: &[VideoCodec]) -> Option<VideoFormat> {
    let stream = parse_video_stream(offer)?;
    for wanted in codecs {
        if let Some(format) = stream
            .formats
            .iter()
            .find(|format| format.encoding.eq_ignore_ascii_case(wanted.name()))
        {
            return Some(format.clone());
        }
    }
    None
}

/// What the peer's answer settled on.
///
/// The peer picks one of the formats the offer listed, and says
/// which: the payload type it uses, the address its RTP comes from
/// and the port it listens on. All three are needed — the payload
/// type to decode the RTP, the address and the port to send it to.
pub fn parse_answer(answer: &[u8], codecs: &[Codec]) -> Option<Answer> {
    let media = parse_media(answer)?;

    // A port of zero says the peer does not want any media.
    if media.port == 0 {
        return None;
    }

    // The peer may answer with several formats. Which one we use is
    // **our** choice, and not the peer's: RFC 3264 §5.1 says that the
    // offer lists the formats in order of preference, and §6.1 asks the
    // answerer to keep that order — but a peer that does not keep it
    // must not be allowed to take the choice away from us.
    //
    // Asterisk is such a peer: it answers with G.722 first whatever
    // the offer said, and a G.722 stream is a stateful one — a single
    // frame the network loses puts the decoder at the other end out of
    // step for the rest of the call, and everything after it is noise.
    // G.711 does not have that problem, and it is what every other
    // phone asks for.
    //
    // pjsip does the same thing: the local codec priority is the one
    // mechanism that decides which codec ends up in the session.
    for wanted in codecs {
        for format in &media.formats {
            let Some(codec) = Codec::from_payload_type(format.payload_type, Some(&format.encoding))
            else {
                continue;
            };
            if codec != *wanted {
                continue;
            }
            return Some(Answer {
                codec,
                payload_type: format.payload_type,
                address: media.address.clone()?,
                port: media.port,
            });
        }
    }

    None
}

/// Where the peer's RTP comes from, in an offer.
///
/// The peer said it in its offer, and it does not change: the answer
/// only confirms the codec.
pub fn media_endpoint(offer: &[u8]) -> Option<(String, u16)> {
    let media = parse_media(offer)?;
    if media.port == 0 {
        return None;
    }
    Some((media.address?, media.port))
}

/// The `application/dtmf-relay` body for one digit.
///
/// RFC 4733 §3: `Signal` is the key, `Duration` is in milliseconds.
pub fn dtmf_relay_body(digit: &str, duration_ms: u32) -> Vec<u8> {
    format!("Signal={digit}\r\nDuration={duration_ms}\r\n").into_bytes()
}

/// The digit and duration from an `application/dtmf-relay` body.
///
/// Returns `None` when the body is not a DTMF relay — a peer may
/// send anything in an `INFO`.
pub fn parse_dtmf_relay(body: &[u8]) -> Option<(String, u32)> {
    let text = std::str::from_utf8(body).ok()?;
    let mut digit = None;
    let mut duration = None;

    for line in text.lines() {
        let (key, value) = line.split_once('=')?;
        match key.trim().to_ascii_lowercase().as_str() {
            "signal" => digit = Some(value.trim().to_string()),
            "duration" => duration = value.trim().parse::<u32>().ok(),
            _ => {}
        }
    }

    Some((digit?, duration.unwrap_or(100)))
}

/// The digit for an RFC 4733 event code.
///
/// RFC 4733 §2.3: the digits are 0-9, `*` is 10, `#` is 11 and
/// `A`-`D` are 12-15.
pub fn digit_from_event_code(code: u8) -> char {
    match code {
        0..=9 => (b'0' + code) as char,
        10 => '*',
        11 => '#',
        12 => 'A',
        13 => 'B',
        14 => 'C',
        15 => 'D',
        _ => '?',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The offer Asterisk sends — G.711 A-law and telephone-event.
    const ASTERISK_OFFER: &str = "v=0\r\n\
o=- 124519 124519 IN IP4 193.178.169.164\r\n\
s=asterisk\r\n\
c=IN IP4 193.178.169.164\r\n\
t=0 0\r\n\
m=audio 50344 RTP/AVP 8 101\r\n\
a=rtpmap:8 PCMA/8000\r\n\
a=rtpmap:101 telephone-event/8000\r\n\
a=ptime:20\r\n";

    /// The offer a G.711 µ-law peer sends.
    const PCMU_OFFER: &str = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n";

    /// The offer a peer sends with a camera: G.711 µ-law and H.264.
    const VIDEO_OFFER: &str = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n";

    /// The offer a peer sends with a codec this build does not speak.
    const VP8_OFFER: &str = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 VP8/90000\r\n";

    /// The codecs this build speaks, in the default order.
    fn codecs() -> Vec<Codec> {
        Codec::ALL.to_vec()
    }

    #[test]
    fn the_offer_is_well_formed() {
        let sdp = String::from_utf8(offer_sdp("10.0.0.5", 41234, 7, &codecs())).unwrap();
        assert!(sdp.starts_with("v=0\r\n"), "{sdp}");
        assert!(sdp.contains("o=- 7 7 IN IP4 10.0.0.5\r\n"), "{sdp}");
        assert!(sdp.contains("c=IN IP4 10.0.0.5\r\n"), "{sdp}");
        assert!(sdp.contains("m=audio 41234 RTP/AVP 0 8 9 111\r\n"), "{sdp}");
        assert!(sdp.contains("a=rtpmap:0 PCMU/8000\r\n"), "{sdp}");
        assert!(sdp.contains("a=rtpmap:8 PCMA/8000\r\n"), "{sdp}");
        assert!(sdp.ends_with("\r\n"), "{sdp}");
        // Every line has to end with CRLF, or some parsers reject the
        // whole body.
        assert!(!sdp.contains("\n\r"), "{sdp}");
    }

    #[test]
    fn the_offer_names_opus_the_way_rfc_7587_says() {
        // Opus is carried on 111 — it has no static payload type — and
        // the rtpmap is always `opus/48000/2`, whatever the stream
        // carries (RFC 7587 §4.1).
        let sdp = String::from_utf8(offer_sdp("10.0.0.5", 41234, 7, &[Codec::Opus])).unwrap();
        assert!(sdp.contains("m=audio 41234 RTP/AVP 111\r\n"), "{sdp}");
        assert!(sdp.contains("a=rtpmap:111 opus/48000/2\r\n"), "{sdp}");
        // And the parameters of the codec are in the offer: the
        // smallest frame, the in-band error correction and the number
        // of channels (RFC 7587 §7).
        assert!(
            sdp.contains("a=fmtp:111 minptime=10;useinbandfec=1;sprop-stereo=0\r\n"),
            "{sdp}"
        );
    }

    #[test]
    fn the_answer_to_an_opus_offer_is_opus() {
        // The peer offers Opus only, and the answer has to name it —
        // with the peer's own payload type and the parameters of our
        // own encoder.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 111\r\n\
a=rtpmap:111 opus/48000/2\r\n";
        let answer = String::from_utf8(answer_sdp(
            offer.as_bytes(),
            "10.0.0.5",
            41234,
            1,
            &codecs(),
        ))
        .unwrap();
        assert!(answer.contains("m=audio 41234 RTP/AVP 111\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:111 opus/48000/2\r\n"), "{answer}");
        assert!(
            answer.contains("a=fmtp:111 minptime=10;useinbandfec=1;sprop-stereo=0\r\n"),
            "{answer}"
        );
    }

    #[test]
    fn the_offer_names_g722_with_the_eight_kilohertz_clock() {
        // The audio is 16 kHz, but the RTP clock is 8 kHz — RFC 3551
        // §4.5.2. A peer that is told 16000 will not understand us.
        let sdp = String::from_utf8(offer_sdp("10.0.0.5", 41234, 7, &[Codec::G722])).unwrap();
        assert!(sdp.contains("m=audio 41234 RTP/AVP 9\r\n"), "{sdp}");
        assert!(sdp.contains("a=rtpmap:9 G722/8000\r\n"), "{sdp}");
        assert!(!sdp.contains("16000"), "{sdp}");
    }

    #[test]
    fn the_offer_names_the_port_the_socket_got() {
        // The port is not a constant any more: it is the one the
        // media socket is bound to.
        let sdp = String::from_utf8(offer_sdp("10.0.0.5", 54321, 1, &codecs())).unwrap();
        assert!(sdp.contains("m=audio 54321 RTP/AVP"), "{sdp}");
    }

    #[test]
    fn the_offer_can_name_one_codec() {
        // The C++ let the user pick the codec. When the user picks
        // one, only that one is offered.
        let sdp = String::from_utf8(offer_sdp("10.0.0.5", 4000, 1, &[Codec::Pcma])).unwrap();
        assert!(sdp.contains("m=audio 4000 RTP/AVP 8\r\n"), "{sdp}");
        assert!(!sdp.contains("PCMU"), "{sdp}");
    }

    #[test]
    fn the_answer_to_an_alaw_offer_is_alaw() {
        // The bug this replaces: the answer used to say PCMU whatever
        // the peer offered. Asterisk offers only PCMA, so the answer
        // was invalid and Asterisk hung up with a BYE.
        let answer = String::from_utf8(answer_sdp(
            ASTERISK_OFFER.as_bytes(),
            "10.0.0.5",
            41234,
            1,
            &codecs(),
        ))
        .unwrap();
        assert!(answer.contains("m=audio 41234 RTP/AVP 8\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:8 PCMA/8000\r\n"), "{answer}");
        assert!(
            !answer.contains("PCMU"),
            "the answer must not name a codec the peer did not offer: {answer}"
        );
    }

    #[test]
    fn the_answer_to_a_ulaw_offer_is_ulaw() {
        let answer = String::from_utf8(answer_sdp(
            PCMU_OFFER.as_bytes(),
            "10.0.0.5",
            4000,
            1,
            &codecs(),
        ))
        .unwrap();
        assert!(answer.contains("m=audio 4000 RTP/AVP 0\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:0 PCMU/8000\r\n"), "{answer}");
    }

    #[test]
    fn a_dynamic_payload_type_is_echoed_back() {
        // The peer put PCMU on a dynamic payload type. The answer has
        // to use the same number — the codec name alone is not enough.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 96\r\n\
a=rtpmap:96 PCMU/8000\r\n";
        let format = choose_format(offer.as_bytes(), &codecs()).expect("a format");
        assert_eq!(format.payload_type, 96);
        assert_eq!(format.encoding, "PCMU");

        let answer =
            String::from_utf8(answer_sdp(offer.as_bytes(), "10.0.0.5", 4000, 1, &codecs()))
                .unwrap();
        assert!(answer.contains("m=audio 4000 RTP/AVP 96\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:96 PCMU/8000\r\n"), "{answer}");
    }

    #[test]
    fn a_codec_nobody_speaks_is_rejected_with_port_zero() {
        // RFC 3264 §6: a port of zero says "no media", and the call
        // itself stays up.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 18\r\n\
a=rtpmap:18 G729/8000\r\n";
        assert!(choose_format(offer.as_bytes(), &codecs()).is_none());

        let answer =
            String::from_utf8(answer_sdp(offer.as_bytes(), "10.0.0.5", 4000, 1, &codecs()))
                .unwrap();
        assert!(answer.contains("m=audio 0 RTP/AVP 0\r\n"), "{answer}");
    }

    #[test]
    fn the_answer_to_a_g722_offer_is_g722() {
        // The wideband codec, on its static payload type.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 9\r\n\
a=rtpmap:9 G722/8000\r\n";
        let format = choose_format(offer.as_bytes(), &codecs()).expect("a format");
        assert_eq!(format.payload_type, 9);
        assert_eq!(format.encoding, "G722");

        let answer =
            String::from_utf8(answer_sdp(offer.as_bytes(), "10.0.0.5", 4000, 1, &codecs()))
                .unwrap();
        assert!(answer.contains("m=audio 4000 RTP/AVP 9\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:9 G722/8000\r\n"), "{answer}");
    }

    #[test]
    fn a_g722_on_a_dynamic_payload_type_is_echoed_back() {
        // A peer may put G.722 on 96. The answer has to use the same
        // number — the codec name alone is not enough.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 96\r\n\
a=rtpmap:96 G722/8000\r\n";
        let format = choose_format(offer.as_bytes(), &codecs()).expect("a format");
        assert_eq!(format.payload_type, 96);

        let answer =
            String::from_utf8(answer_sdp(offer.as_bytes(), "10.0.0.5", 4000, 1, &codecs()))
                .unwrap();
        assert!(answer.contains("m=audio 4000 RTP/AVP 96\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:96 G722/8000\r\n"), "{answer}");
    }

    #[test]
    fn an_offer_without_an_rtpmap_uses_the_static_table() {
        let offer = "v=0\r\nm=audio 4000 RTP/AVP 0\r\n";
        let formats = offered_formats(offer.as_bytes());
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].payload_type, 0);
        assert_eq!(formats[0].encoding, "PCMU");
        assert_eq!(formats[0].clock_rate, 8000);
    }

    #[test]
    fn the_offer_formats_are_listed_in_order() {
        let formats = offered_formats(ASTERISK_OFFER.as_bytes());
        assert_eq!(formats.len(), 2);
        assert_eq!(formats[0].payload_type, 8);
        assert_eq!(formats[0].encoding, "PCMA");
        assert_eq!(formats[1].payload_type, 101);
        assert_eq!(formats[1].encoding, "telephone-event");
    }

    #[test]
    fn an_offer_with_no_media_lists_no_formats() {
        assert!(offered_formats(b"").is_empty());
        assert!(offered_formats(b"v=0\r\n").is_empty());
    }

    #[test]
    fn the_media_port_and_address_are_read() {
        let media = parse_media(ASTERISK_OFFER.as_bytes()).expect("the media");
        assert_eq!(media.port, 50344);
        assert_eq!(media.address.as_deref(), Some("193.178.169.164"));
    }

    #[test]
    fn a_media_level_address_wins_over_the_session_level_one() {
        // RFC 4566 §5.7: the media level `c=` overrides the session
        // level. A peer that sends its RTP from a different host than
        // the one it describes in the session part is not rare.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
c=IN IP4 192.168.1.50\r\n\
a=rtpmap:0 PCMU/8000\r\n";
        let media = parse_media(offer.as_bytes()).expect("the media");
        assert_eq!(media.address.as_deref(), Some("192.168.1.50"));
    }

    #[test]
    fn a_video_stream_does_not_confuse_the_audio_one() {
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n";
        let media = parse_media(offer.as_bytes()).expect("the media");
        assert_eq!(media.port, 4000);
        assert_eq!(media.formats.len(), 1);
        assert_eq!(media.formats[0].encoding, "PCMU");
    }

    #[test]
    fn an_answer_says_which_codec_the_peer_chose() {
        // Asterisk answers our offer with A-law, on the static
        // payload type 8.
        let answer = "v=0\r\n\
o=- 124519 124519 IN IP4 193.178.169.164\r\n\
s=asterisk\r\n\
c=IN IP4 193.178.169.164\r\n\
t=0 0\r\n\
m=audio 50344 RTP/AVP 8\r\n\
a=rtpmap:8 PCMA/8000\r\n\
a=ptime:20\r\n";
        let parsed = parse_answer(answer.as_bytes(), &codecs()).expect("an answer");
        assert_eq!(parsed.codec, Codec::Pcma);
        assert_eq!(parsed.payload_type, 8);
        assert_eq!(parsed.address, "193.178.169.164");
        assert_eq!(parsed.port, 50344);
    }

    #[test]
    fn an_answer_on_a_dynamic_payload_type_is_honoured() {
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 5000 RTP/AVP 96\r\n\
a=rtpmap:96 PCMU/8000\r\n";
        let parsed = parse_answer(answer.as_bytes(), &codecs()).expect("an answer");
        assert_eq!(parsed.codec, Codec::Pcmu);
        assert_eq!(parsed.payload_type, 96);
        assert_eq!(parsed.port, 5000);
    }

    #[test]
    fn an_answer_that_refuses_the_media_is_no_answer() {
        // `m=audio 0` says the peer does not want any media.
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 0 RTP/AVP 0\r\n";
        assert!(parse_answer(answer.as_bytes(), &codecs()).is_none());
    }

    #[test]
    fn an_answer_in_a_codec_we_do_not_speak_is_no_answer() {
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 5000 RTP/AVP 18\r\n\
a=rtpmap:18 G729/8000\r\n";
        assert!(parse_answer(answer.as_bytes(), &codecs()).is_none());
    }

    #[test]
    fn an_answer_in_g722_is_an_answer() {
        // G.722 is one of ours now, so an answer that names it is
        // understood — with the payload type the peer put it on.
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 5000 RTP/AVP 9\r\n\
a=rtpmap:9 G722/8000\r\n";
        let parsed = parse_answer(answer.as_bytes(), &codecs()).expect("an answer");
        assert_eq!(parsed.codec, Codec::G722);
        assert_eq!(parsed.payload_type, 9);
        assert_eq!(parsed.port, 5000);
    }

    #[test]
    fn the_peer_does_not_get_to_choose_the_codec() {
        // Asterisk answers with G.722 first, whatever the offer said.
        // Our own preference decides, and G.711 comes first — a G.722
        // stream is a stateful one, and a single frame the network
        // loses puts the decoder at the other end out of step for the
        // rest of the call.
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 5000 RTP/AVP 9 8 0\r\n\
a=rtpmap:9 G722/8000\r\n\
a=rtpmap:8 PCMA/8000\r\n\
a=rtpmap:0 PCMU/8000\r\n";
        let parsed = parse_answer(answer.as_bytes(), &codecs()).expect("an answer");
        assert_eq!(parsed.codec, Codec::Pcmu);
        assert_eq!(parsed.payload_type, 0);
        assert_eq!(parsed.port, 5000);
    }

    #[test]
    fn our_own_order_decides_and_not_the_peers() {
        // The same answer, and a preference that puts G.722 first: now
        // G.722 is what the call uses.
        let answer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 5000 RTP/AVP 9 8 0\r\n\
a=rtpmap:9 G722/8000\r\n\
a=rtpmap:8 PCMA/8000\r\n\
a=rtpmap:0 PCMU/8000\r\n";
        let preference = vec![Codec::G722, Codec::Pcma, Codec::Pcmu];
        let parsed = parse_answer(answer.as_bytes(), &preference).expect("an answer");
        assert_eq!(parsed.codec, Codec::G722);
        assert_eq!(parsed.payload_type, 9);
    }

    #[test]
    fn the_peer_endpoint_comes_out_of_the_offer() {
        let endpoint = media_endpoint(ASTERISK_OFFER.as_bytes()).expect("an endpoint");
        assert_eq!(endpoint, ("193.178.169.164".to_string(), 50344));
    }

    #[test]
    fn the_dtmf_body_follows_rfc_4733() {
        let body = String::from_utf8(dtmf_relay_body("5", 120)).unwrap();
        assert_eq!(body, "Signal=5\r\nDuration=120\r\n");
    }

    #[test]
    fn a_dtmf_body_round_trips() {
        let (digit, duration) = parse_dtmf_relay(&dtmf_relay_body("7", 250)).unwrap();
        assert_eq!(digit, "7");
        assert_eq!(duration, 250);
    }

    #[test]
    fn a_dtmf_body_without_a_duration_still_parses() {
        let (digit, duration) = parse_dtmf_relay(b"Signal=#\r\n").unwrap();
        assert_eq!(digit, "#");
        assert_eq!(duration, 100);
    }

    #[test]
    fn the_event_codes_map_to_digits() {
        assert_eq!(digit_from_event_code(0), '0');
        assert_eq!(digit_from_event_code(9), '9');
        assert_eq!(digit_from_event_code(10), '*');
        assert_eq!(digit_from_event_code(11), '#');
        assert_eq!(digit_from_event_code(12), 'A');
        assert_eq!(digit_from_event_code(99), '?');
    }

    #[test]
    fn something_that_is_not_a_dtmf_body_is_rejected() {
        assert!(parse_dtmf_relay(b"hello").is_none());
        assert!(parse_dtmf_relay(b"").is_none());
    }

    #[test]
    fn the_offer_with_video_has_two_media_lines() {
        // The video is a second stream: a second port, a second `m=`
        // line, a second set of attributes. The peer reads two `m=`
        // lines out of the offer.
        let sdp = String::from_utf8(offer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            7,
            &codecs(),
            VideoCodec::ALL,
        ))
        .unwrap();
        let media_lines: Vec<&str> = sdp.lines().filter(|line| line.starts_with("m=")).collect();
        assert_eq!(media_lines.len(), 2, "{sdp}");
        assert_eq!(media_lines[0], "m=audio 41234 RTP/AVP 0 8 9 111");
        assert_eq!(media_lines[1], "m=video 41236 RTP/AVP 96");
        // The video clock is 90 kHz whatever the frame rate is (RFC
        // 6184 §8.1), and the parameters say what the encoder makes.
        assert!(sdp.contains("a=rtpmap:96 H264/90000\r\n"), "{sdp}");
        assert!(
            sdp.contains("a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n"),
            "{sdp}"
        );
    }

    #[test]
    fn the_answer_to_a_video_offer_has_the_video_line() {
        let answer = String::from_utf8(answer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            VIDEO_OFFER.as_bytes(),
            &codecs(),
            VideoCodec::ALL,
        ))
        .unwrap();
        // The answer carries **our** video port: the peer reads it
        // out of the answer and sends its picture there.
        assert!(answer.contains("m=video 41236 RTP/AVP 96\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:96 H264/90000\r\n"), "{answer}");
        assert!(
            answer.contains("a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n"),
            "{answer}"
        );
        // And the audio of the call is untouched.
        assert!(answer.contains("m=audio 41234 RTP/AVP 0\r\n"), "{answer}");
    }

    #[test]
    fn the_answer_to_an_audio_offer_has_no_video() {
        let answer = answer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            PCMU_OFFER.as_bytes(),
            &codecs(),
            VideoCodec::ALL,
        );
        assert!(!String::from_utf8_lossy(&answer).contains("m=video"));
        // The bytes of the audio answer do not move: a peer that
        // offers no video gets exactly the answer it got before.
        assert_eq!(
            answer,
            answer_sdp(PCMU_OFFER.as_bytes(), "10.0.0.5", 41234, 1, &codecs())
        );
    }

    #[test]
    fn the_answer_is_audio_only_when_the_video_is_not_ours() {
        // RFC 3264 §6: a port of zero is the polite way of saying
        // "no", and the audio of the call goes on either way.
        let answer = answer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            VP8_OFFER.as_bytes(),
            &codecs(),
            VideoCodec::ALL,
        );
        assert!(!String::from_utf8_lossy(&answer).contains("m=video"));
        assert!(
            String::from_utf8_lossy(&answer).contains("m=audio 41234 RTP/AVP 0\r\n"),
            "the audio of the call must stay up"
        );
        assert_eq!(
            answer,
            answer_sdp(VP8_OFFER.as_bytes(), "10.0.0.5", 41234, 1, &codecs())
        );
    }

    #[test]
    fn a_video_on_a_dynamic_payload_type_is_echoed_back() {
        // A peer may put H.264 on 97. The answer has to use the same
        // number — the codec name alone is not enough.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 97\r\n\
a=rtpmap:97 H264/90000\r\n";
        let answer = String::from_utf8(answer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            offer.as_bytes(),
            &codecs(),
            VideoCodec::ALL,
        ))
        .unwrap();
        assert!(answer.contains("m=video 41236 RTP/AVP 97\r\n"), "{answer}");
        assert!(answer.contains("a=rtpmap:97 H264/90000\r\n"), "{answer}");
    }

    #[test]
    fn the_video_of_an_offer_is_read() {
        let video = parse_video(VIDEO_OFFER.as_bytes()).expect("the video");
        assert_eq!(video.port, 4002);
        assert_eq!(video.payload_type, 96);
        assert_eq!(video.encoding, "H264");
        // The session level `c=` line applies to the video stream as
        // well (RFC 4566 §5.7).
        assert_eq!(video.address.as_deref(), Some("10.0.0.1"));
        assert!(has_video(VIDEO_OFFER.as_bytes()));
        // And there are no parameter sets: the offer does not carry
        // any.
        assert!(video.parameter_sets.is_none());
    }

    #[test]
    fn the_parameter_sets_of_the_peer_are_read() {
        // RFC 6184 §8.2.2: a peer may put the sequence parameter set
        // and the picture parameter set in the `fmtp` line instead of
        // in the stream.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 packetization-mode=1;profile-level-id=42e01f;sprop-parameter-sets=Z0IAH6ZQFAFuwEQ==,aM48gA==\r\n";
        let video = parse_video(offer.as_bytes()).expect("the video");
        assert_eq!(
            video.parameter_sets.as_deref(),
            Some("Z0IAH6ZQFAFuwEQ==,aM48gA==")
        );

        // The parameter sets belong to the payload type they were
        // written for: a second format with a line of its own keeps
        // its own.
        let two = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=video 4002 RTP/AVP 96 97\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 sprop-parameter-sets=AAAA\r\n\
a=rtpmap:97 H264/90000\r\n\
a=fmtp:97 sprop-parameter-sets=BBBB\r\n";
        let stream = parse_video(two.as_bytes()).expect("the video");
        assert_eq!(stream.parameter_sets.as_deref(), Some("AAAA"));
    }

    #[test]
    fn an_fmtp_line_without_parameter_sets_has_none() {
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 packetization-mode=1;profile-level-id=42e01f\r\n";
        let video = parse_video(offer.as_bytes()).expect("the video");
        assert!(video.parameter_sets.is_none());

        // An empty value is no value.
        let empty = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=video 4002 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 sprop-parameter-sets=\r\n";
        assert!(
            parse_video(empty.as_bytes())
                .expect("the video")
                .parameter_sets
                .is_none()
        );
    }

    #[test]
    fn a_media_level_address_wins_over_the_session_level_one_for_the_video() {
        // RFC 4566 §5.7: the media level `c=` overrides the session
        // level, and the video stream is a media description of its
        // own.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 4002 RTP/AVP 96\r\n\
c=IN IP4 192.168.1.50\r\n\
a=rtpmap:96 H264/90000\r\n";
        let video = parse_video(offer.as_bytes()).expect("the video");
        assert_eq!(video.address.as_deref(), Some("192.168.1.50"));
    }

    #[test]
    fn an_sdp_without_video_has_no_video() {
        assert!(parse_video(PCMU_OFFER.as_bytes()).is_none());
        assert!(parse_video(b"").is_none());
        assert!(!has_video(PCMU_OFFER.as_bytes()));
    }

    #[test]
    fn a_video_line_with_port_zero_is_no_video() {
        // RFC 3264 §6: the port of zero says "no video". A sender
        // that opened a stream to port zero would send its picture
        // into the void.
        let offer = "v=0\r\n\
o=- 1 1 IN IP4 10.0.0.1\r\n\
s=-\r\n\
c=IN IP4 10.0.0.1\r\n\
t=0 0\r\n\
m=audio 4000 RTP/AVP 0\r\n\
a=rtpmap:0 PCMU/8000\r\n\
m=video 0 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n";
        assert!(parse_video(offer.as_bytes()).is_none());
        assert!(!has_video(offer.as_bytes()));
        // And the answer to it is audio only: the peer said no.
        let answer = String::from_utf8(answer_sdp_with_video(
            "10.0.0.5",
            41234,
            41236,
            offer.as_bytes(),
            &codecs(),
            VideoCodec::ALL,
        ))
        .unwrap();
        assert!(!answer.contains("m=video"), "{answer}");
        assert!(answer.contains("m=audio 41234 RTP/AVP 0\r\n"), "{answer}");
    }
}
