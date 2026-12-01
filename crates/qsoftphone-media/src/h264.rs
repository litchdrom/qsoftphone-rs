//! H.264 (RFC 6184): the encoder and the decoder.
//!
//! The codec is **Cisco's own**, through the `openh264` crate: the
//! Rust wrapper (BSD-2) over Cisco's C source, which the crate
//! compiles **inside the tree** — no system package, no network at
//! build time. It brings `openh264-sys2` and `nasm-rs` with it, and
//! those are the only three package names this milestone adds.
//!
//! ## What the codec is given, and what it gives back
//!
//! The encoder takes an **I420 frame** — the luma plane and the two
//! chroma planes — and gives back an **access unit**: the bytes of one
//! frame, in Annex B form (the NAL units with their start codes).
//!
//! The RTP layer is what turns that into packets: RFC 6184 §5.4's
//! single-NAL-unit and FU-A forms are the `rtc-rtp` payloader's job, and
//! this module does not do it. The decoder takes the access unit back
//! and gives an I420 frame.
//!
//! ## The profile is not a detail
//!
//! The encoder speaks **baseline at level 3.1** — the
//! `profile-level-id=42e01f` the SDP offers (RFC 6184 §8.1). That
//! line in the SDP is a promise, and a peer keeps it: a desktop phone
//! that only decodes baseline drops a main-profile stream on the
//! floor rather than the call, and the picture is what the user came
//! for.
//!
//! ## The state
//!
//! The encoder and the decoder both keep a state — the reference
//! frames, the rate control, the parameter sets — so there is one
//! encoder per stream and one decoder per stream, and neither of them
//! can be cloned.

use openh264::OpenH264API;
use openh264::decoder::{DecodedYUV, Decoder, DecoderConfig};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, Level, Profile, RateControlMode,
};
use openh264::formats::YUVSource;

use crate::frame::VideoFrame;

/// Why the codec could not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H264Error {
    /// The codec refused the frame.
    ///
    /// The system's own words are kept: they say more than anything
    /// this build could make up about why a frame was refused.
    Codec(String),
}

/// The error, in a sentence.
///
/// The sentence is the codec's own words, and nothing around them:
/// the caller knows what it was doing, and the codec knows why it
/// said no.
impl std::fmt::Display for H264Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Codec(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for H264Error {}

/// The encoder: an I420 frame in, an access unit out.
///
/// One per stream: the codec remembers the frames it has coded, and
/// the two ends of a call cannot share one.
pub struct H264Encoder {
    /// The codec itself.
    inner: Encoder,
    /// The width the encoder was made for.
    width: u32,
    /// The height the encoder was made for.
    height: u32,
}

impl H264Encoder {
    /// An encoder for frames of the given size.
    ///
    /// `bitrate` is in bits per second and `framerate` in frames per
    /// second; the codec needs both, because a frame rate is what makes
    /// a bit rate mean anything.
    ///
    /// The codec is put in bitrate mode with the rate given here: a
    /// frame rate and a bit rate together are what let it spend the
    /// bits of a second over the frames of that second.
    ///
    /// # Errors
    ///
    /// A size the codec cannot take — no side at all, or an odd one,
    /// because 4:2:0 keeps one chroma sample for every two luma
    /// samples and an odd side leaves the codec guessing where the
    /// chroma plane ends — a frame rate or a bit rate of zero, or a
    /// codec that would not start at all.
    ///
    /// The last one means there is no picture in this call. The call
    /// itself is not affected: the video is off and the audio goes on.
    pub fn new(width: u32, height: u32, bitrate: u32, framerate: u32) -> Result<Self, H264Error> {
        if width == 0 || height == 0 {
            return Err(H264Error::Codec(
                "a picture of no size is not a picture the codec can code".to_string(),
            ));
        }
        if width % 2 != 0 || height % 2 != 0 {
            return Err(H264Error::Codec(format!(
                "the codec codes 4:2:0, so {width}x{height} is not a size it can take"
            )));
        }
        if bitrate == 0 {
            return Err(H264Error::Codec(
                "a bit rate of zero is no rate at all".to_string(),
            ));
        }
        if framerate == 0 {
            return Err(H264Error::Codec(
                "a frame rate of zero is no rate at all".to_string(),
            ));
        }

        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(framerate as f32))
            // The bitrate mode is what spends the bits of a second over
            // the frames of that second. It comes with the codec's own
            // frame skipping, and the two belong together: a codec
            // that is told to keep to a bit rate without being allowed
            // to drop a frame cannot keep to it at all.
            .rate_control_mode(RateControlMode::Bitrate)
            // Baseline at level 3.1: the `profile-level-id=42e01f` the
            // SDP offers (RFC 6184 §8.1).
            .profile(Profile::Baseline)
            .level(Level::Level_3_1);

        let inner = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| H264Error::Codec(e.to_string()))?;

        Ok(Self {
            inner,
            width,
            height,
        })
    }

    /// Encode one frame.
    ///
    /// The bytes are the access unit: the NAL units of the frame, in
    /// Annex B form. They are what the RTP payloader takes.
    ///
    /// **An empty access unit means the codec dropped the frame.** That
    /// is the rate control doing its work: a picture that costs more
    /// than the bit rate allows is not coded at all rather than coded
    /// and sent over the limit. The sender skips that frame slot —
    /// an empty packet on the wire is worse than no packet.
    ///
    /// # Errors
    ///
    /// A frame of another size than the encoder was made for, a frame
    /// whose planes do not match its size, or a codec that refused the
    /// picture. The last one means the frame is lost — the caller may
    /// carry on and send the next one.
    pub fn encode(&mut self, frame: &VideoFrame) -> Result<Vec<u8>, H264Error> {
        if frame.width != self.width || frame.height != self.height {
            return Err(H264Error::Codec(format!(
                "the encoder was made for {}x{} frames and was given a {}x{} one",
                self.width, self.height, frame.width, frame.height
            )));
        }
        if !frame.is_sound() {
            return Err(H264Error::Codec(
                "the planes of the frame do not match its size".to_string(),
            ));
        }

        let source = FrameSource { frame };
        let bitstream = self
            .inner
            .encode(&source)
            .map_err(|e| H264Error::Codec(e.to_string()))?;

        Ok(bitstream.to_vec())
    }

    /// Ask the codec for a keyframe on the next frame.
    ///
    /// A keyframe is a frame a decoder can start from: it does not
    /// depend on the frames before it, and it carries the parameter
    /// sets. The codec codes the first frame of a stream as one, and
    /// every frame after it as a difference — so a peer that joined
    /// late, or that lost the first packet, has nothing to decode
    /// from. A stream that says "here is a keyframe" every few seconds
    /// is a stream a peer can always start from.
    pub fn force_keyframe(&mut self) {
        self.inner.force_intra_frame();
    }
}

/// The decoder: an access unit in, an I420 frame out.
///
/// One per stream, for the same reason the encoder is: the codec
/// remembers the frames it has decoded.
pub struct H264Decoder {
    /// The codec itself — `None` when it would not start, which is a
    /// broken build rather than a broken call.
    inner: Option<Decoder>,
}

impl H264Decoder {
    /// A decoder that is ready for the first frame.
    ///
    /// A codec that would not start leaves a decoder that gives no
    /// frames: the picture stays black and the call goes on, which is
    /// better than a panic on the thread that opens the video.
    pub fn new() -> Self {
        let inner = Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new()).ok();
        Self { inner }
    }

    /// Decode one access unit.
    ///
    /// `None` when the bytes are not a frame yet — the decoder may
    /// need more of them, or they may not be a frame at all.
    ///
    /// The bytes are refused, not crashed on: a peer that sends
    /// rubbish, or a packet that was cut in half on the way, is
    /// something the video stream sees every now and then, and it is
    /// not worth a panic.
    ///
    /// The timestamp of the frame is left at zero. The 90 kHz video
    /// clock (RFC 6184 §8.1) belongs to the RTP layer, which is the
    /// only place that knows where the packet was in the call.
    pub fn decode(&mut self, data: &[u8]) -> Option<VideoFrame> {
        if data.is_empty() {
            return None;
        }
        let inner = self.inner.as_mut()?;
        let decoded = inner.decode(data).ok()??;
        frame_from(decoded)
    }
}

impl Default for H264Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// The parameter sets of a video stream, as they travel in the SDP.
///
/// RFC 6184 §8.2.2 puts them in the `sprop-parameter-sets` parameter
/// of the `fmtp` line: the sequence parameter set and the picture
/// parameter set, base64 encoded (RFC 4648 §4) and separated by a
/// comma.
///
/// The bytes that come back are in **Annex B** form — each NAL unit
/// with its start code in front of it — because that is what the
/// decoder takes. A peer that sends its parameter sets this way has
/// not sent them in the stream, so they are handed to the decoder
/// before the first picture: without them the decoder does not know
/// what size the picture is, and every frame comes back empty.
///
/// `None` when the value is not base64, or when there is nothing in
/// it.
pub fn parameter_sets(value: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let nalu = decode_base64(part)?;
        if nalu.is_empty() {
            continue;
        }
        // The start code in front of the NAL unit: the decoder reads a
        // byte stream, not a list of NAL units.
        bytes.extend_from_slice(&[0, 0, 0, 1]);
        bytes.extend_from_slice(&nalu);
    }
    if bytes.is_empty() { None } else { Some(bytes) }
}

/// The parameter sets of a video stream, as they go into the SDP.
///
/// RFC 6184 §8.2.2: the `sprop-parameter-sets` value — the sequence
/// parameter set and the picture parameter set, base64 encoded
/// (RFC 4648 §4) and separated by a comma.
///
/// The NAL units are given **without** their start codes: that is what
/// the SDP carries, and it is what [`parameter_sets`] reads back.
///
/// An empty list gives an empty value: a stream with no parameter sets
/// has nothing to say.
pub fn parameter_sets_base64(nalus: &[&[u8]]) -> String {
    nalus
        .iter()
        .map(|nalu| encode_base64(nalu))
        .collect::<Vec<_>>()
        .join(",")
}

/// Encode base64 (RFC 4648 §4).
///
/// The alphabet is the standard one, with `+` and `/`, and the padding
/// at the end.
fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// The NAL units of an access unit, without their start codes.
///
/// The access unit the encoder gives is in Annex B form: the NAL units
/// one after the other, each with its start code in front of it. The
/// units are what the RTP layer takes, and the parameter sets are two
/// of them — the first two of a keyframe.
///
/// The start codes are left out: a NAL unit in the SDP has none (RFC
/// 6184 §8.2.2), and a NAL unit in an RTP packet has none either.
pub fn nal_units(access_unit: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 < access_unit.len() {
        if access_unit[index] == 0 && access_unit[index + 1] == 0 && access_unit[index + 2] == 1 {
            starts.push(index);
            index += 4;
        } else {
            index += 1;
        }
    }
    let mut units = Vec::new();
    for (number, start) in starts.iter().enumerate() {
        let content = start + 3;
        let end = starts.get(number + 1).copied().unwrap_or(access_unit.len());
        units.push(access_unit[content..end].to_vec());
    }
    units
}

/// The type of every NAL unit in an access unit.
///
/// The types are the ones of the H.264 table (RFC 6184 §5.1): 7 is
/// the sequence parameter set, 8 the picture parameter set, 5 an IDR
/// slice, 1 a slice that is not one, 24 a STAP-A aggregate and 28 a
/// FU-A fragment.
///
/// It is what says whether a stream can be decoded at all: a stream
/// that carries no parameter set and no IDR slice is a stream that
/// gives a decoder nothing to start from.
pub fn nal_types(access_unit: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut index = 0;
    while index + 3 < access_unit.len() {
        if access_unit[index] == 0 && access_unit[index + 1] == 0 && access_unit[index + 2] == 1 {
            types.push(access_unit[index + 3] & 0x1F);
            index += 4;
        } else {
            index += 1;
        }
    }
    types
}

/// Decode base64 (RFC 4648 §4).
///
/// The alphabet is the standard one, with `+` and `/`, and the padding
/// at the end. A character that is not in the alphabet is a value
/// this build cannot read: `None`.
fn decode_base64(value: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(value.len() / 4 * 3);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in value.bytes() {
        if byte == b'=' {
            // The padding: the value ends here.
            break;
        }
        if byte.is_ascii_whitespace() {
            continue;
        }
        let six = base64_value(byte)?;
        buffer = (buffer << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buffer >> bits) & 0xFF) as u8);
            // Only the bits that have not been read yet are kept.
            buffer &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

/// The value of one base64 character.
fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// The frame, as the codec wants to see it: three planes and their
/// strides.
///
/// This is a view of the frame and not a copy of it — the codec only
/// reads the planes.
struct FrameSource<'a> {
    /// The frame being coded.
    frame: &'a VideoFrame,
}

impl YUVSource for FrameSource<'_> {
    fn dimensions(&self) -> (usize, usize) {
        (self.frame.width as usize, self.frame.height as usize)
    }

    fn strides(&self) -> (usize, usize, usize) {
        let width = self.frame.width as usize;
        // The chroma planes are half as wide: 4:2:0 keeps one chroma
        // sample for every two luma samples across a row.
        (width, width / 2, width / 2)
    }

    fn y(&self) -> &[u8] {
        &self.frame.y
    }

    fn u(&self) -> &[u8] {
        &self.frame.u
    }

    fn v(&self) -> &[u8] {
        &self.frame.v
    }
}

/// The decoded picture, as a frame.
///
/// The codec hands the picture back in buffers whose rows are padded
/// out to a block boundary, so the rows are copied out one by one and
/// the padding is left behind.
fn frame_from(decoded: DecodedYUV<'_>) -> Option<VideoFrame> {
    let (width, height) = decoded.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let (y_stride, u_stride, _) = decoded.strides();
    let chroma_width = width / 2;
    let chroma_height = height / 2;

    let mut frame = VideoFrame {
        width: width as u32,
        height: height as u32,
        y: vec![0; width * height],
        u: vec![0; chroma_width * chroma_height],
        v: vec![0; chroma_width * chroma_height],
        timestamp: 0,
    };

    for (row, chunk) in frame.y.chunks_exact_mut(width).enumerate() {
        let start = row * y_stride;
        chunk.copy_from_slice(decoded.y().get(start..start + width)?);
    }
    for (row, chunk) in frame.u.chunks_exact_mut(chroma_width).enumerate() {
        let start = row * u_stride;
        chunk.copy_from_slice(decoded.u().get(start..start + chroma_width)?);
    }
    for (row, chunk) in frame.v.chunks_exact_mut(chroma_width).enumerate() {
        let start = row * u_stride;
        chunk.copy_from_slice(decoded.v().get(start..start + chroma_width)?);
    }

    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The size the tests code at.
    const WIDTH: u32 = 160;
    const HEIGHT: u32 = 120;

    /// The luma of the dark half of the test picture.
    const DARK: i64 = 60;

    /// The luma of the bright half of the test picture.
    const BRIGHT: i64 = 190;

    /// How far the luma may move and still be the same picture.
    ///
    /// H.264 is lossy: the transform and the quantiser move the luma
    /// of a block by a few levels, and the codec works on the
    /// macroblock rather than on the pixel. A tenth of the 0..255
    /// range is far more than that, and far less than the difference
    /// between the two halves of the test picture — so the test still
    /// fails if the decoder swaps the halves or hands back a grey
    /// frame.
    const LUMA_TOLERANCE: i64 = 25;

    /// The bit rate the tests code at.
    ///
    /// A generous one: the test is about the codec working at all, not
    /// about how many bytes a frame costs. It also keeps the rate
    /// control from dropping a frame, which it is allowed to do when
    /// the picture costs more than the bit rate allows.
    const BITRATE: u32 = 2_000_000;

    /// The frame rate the tests code at.
    const FRAMERATE: u32 = 15;

    /// A picture of two halves: a dark one and a bright one.
    ///
    /// The chroma is left neutral — the test is about the luma, and a
    /// coloured picture would only make the numbers harder to read.
    fn test_frame() -> VideoFrame {
        let mut frame = VideoFrame::new(WIDTH, HEIGHT);
        let width = WIDTH as usize;
        let half = width / 2;
        for row in frame.y.chunks_exact_mut(width) {
            for byte in &mut row[..half] {
                *byte = DARK as u8;
            }
            for byte in &mut row[half..] {
                *byte = BRIGHT as u8;
            }
        }
        frame
    }

    /// The average luma of the left or the right half of a frame.
    fn half_luma(frame: &VideoFrame, left: bool) -> i64 {
        let width = frame.width as usize;
        let half = width / 2;
        let mut sum = 0i64;
        for row in frame.y.chunks_exact(width) {
            let part = if left { &row[..half] } else { &row[half..] };
            sum += part.iter().map(|&byte| i64::from(byte)).sum::<i64>();
        }
        sum / (half * frame.height as usize) as i64
    }

    #[test]
    fn a_frame_survives_the_round_trip() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let frame = test_frame();

        let bytes = encoder.encode(&frame).expect("the access unit");
        assert!(!bytes.is_empty(), "the access unit is empty");
        // The access unit is in Annex B form: the NAL units carry
        // their start codes, which is what the RTP payloader expects
        // to find (RFC 6184 §5.4).
        assert!(
            bytes.starts_with(&[0, 0, 0, 1]),
            "the access unit is not in Annex B form"
        );

        let mut decoder = H264Decoder::new();
        let decoded = decoder.decode(&bytes).expect("the decoded frame");
        assert_eq!(decoded.width, WIDTH);
        assert_eq!(decoded.height, HEIGHT);
        assert!(decoded.is_sound(), "the decoded planes do not fit");

        let left = half_luma(&decoded, true);
        let right = half_luma(&decoded, false);
        assert!(
            (left - DARK).abs() <= LUMA_TOLERANCE,
            "the dark half came back as {left}"
        );
        assert!(
            (right - BRIGHT).abs() <= LUMA_TOLERANCE,
            "the bright half came back as {right}"
        );
    }

    #[test]
    fn a_frame_of_another_size_is_refused() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let wrong = VideoFrame::new(WIDTH * 2, HEIGHT * 2);
        assert!(
            encoder.encode(&wrong).is_err(),
            "a frame of another size was accepted"
        );

        // The refused frame did not put the encoder out of step: the
        // next frame of the right size still goes through.
        let frame = test_frame();
        assert!(encoder.encode(&frame).is_ok());
    }

    #[test]
    fn a_frame_whose_planes_are_wrong_is_refused() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let mut frame = test_frame();
        frame.y.truncate(10);
        assert!(
            encoder.encode(&frame).is_err(),
            "a frame with the wrong planes was accepted"
        );
    }

    #[test]
    fn a_size_the_codec_cannot_take_is_refused() {
        assert!(
            H264Encoder::new(WIDTH + 1, HEIGHT, BITRATE, FRAMERATE).is_err(),
            "an odd width was accepted"
        );
        assert!(
            H264Encoder::new(WIDTH, HEIGHT + 1, BITRATE, FRAMERATE).is_err(),
            "an odd height was accepted"
        );
        assert!(
            H264Encoder::new(0, HEIGHT, BITRATE, FRAMERATE).is_err(),
            "a width of nothing was accepted"
        );
        assert!(
            H264Encoder::new(WIDTH, HEIGHT, 0, FRAMERATE).is_err(),
            "a bit rate of nothing was accepted"
        );
        assert!(
            H264Encoder::new(WIDTH, HEIGHT, BITRATE, 0).is_err(),
            "a frame rate of nothing was accepted"
        );
    }

    #[test]
    fn the_error_says_what_the_codec_said() {
        let error = H264Error::Codec("the picture was too big".to_string());
        assert_eq!(error.to_string(), "the picture was too big");
    }

    #[test]
    fn bytes_that_are_not_a_frame_are_no_frame() {
        let mut decoder = H264Decoder::new();

        // Nothing at all.
        assert!(decoder.decode(&[]).is_none());

        // Bytes with no start code in them: not a bitstream.
        assert!(decoder.decode(b"not a frame at all").is_none());

        // A NAL unit that carries no picture: the access unit
        // delimiter, which is a valid NAL and no frame.
        assert!(decoder.decode(&[0, 0, 0, 1, 0x09, 0x10]).is_none());

        // The decoder is still working afterwards.
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let bytes = encoder.encode(&test_frame()).expect("the access unit");
        assert!(decoder.decode(&bytes).is_some());
    }

    #[test]
    fn a_keyframe_carries_the_parameter_sets() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");

        // The first frame of a stream is a keyframe: the sequence
        // parameter set, the picture parameter set and the slice.
        let first = encoder.encode(&test_frame()).expect("the access unit");
        assert_eq!(nal_types(&first), vec![7, 8, 5]);

        // The frames after it are differences. On their own they are
        // nothing: a decoder that got one of them has no picture.
        let second = encoder.encode(&test_frame()).expect("the access unit");
        assert_eq!(nal_types(&second), vec![1]);

        // A keyframe that is asked for carries the parameter sets
        // again. That is what puts a peer that joined late back in the
        // picture.
        encoder.force_keyframe();
        let third = encoder.encode(&test_frame()).expect("the access unit");
        assert_eq!(nal_types(&third), vec![7, 8, 5]);
    }

    #[test]
    fn base64_is_read_the_way_the_rfc_says() {
        assert_eq!(decode_base64("AA==").as_deref(), Some(&[0u8][..]));
        assert_eq!(decode_base64("AAA=").as_deref(), Some(&[0u8, 0u8][..]));
        assert_eq!(decode_base64("AAAA").as_deref(), Some(&[0u8, 0u8, 0u8][..]));
        assert_eq!(
            decode_base64("aGVsbG8=").as_deref(),
            Some(b"hello".as_slice())
        );
        // A character that is not in the alphabet is a value this
        // build cannot read.
        assert!(decode_base64("not base64!").is_none());
    }

    #[test]
    fn base64_is_written_the_way_the_rfc_says() {
        assert_eq!(encode_base64(&[0u8]), "AA==");
        assert_eq!(encode_base64(&[0u8, 0u8]), "AAA=");
        assert_eq!(encode_base64(&[0u8, 0u8, 0u8]), "AAAA");
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn the_parameter_sets_survive_the_round_trip() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let keyframe = encoder.encode(&test_frame()).expect("the access unit");
        let units = nal_units(&keyframe);
        assert_eq!(units.len(), 3, "the keyframe is not SPS, PPS and an IDR");

        // The two parameter sets, as they go into the SDP.
        let value = parameter_sets_base64(&[&units[0], &units[1]]);
        assert!(
            value.contains(','),
            "the two parameter sets are not separated"
        );

        // And as they come back out of it: in Annex B form, with a
        // start code in front of each of them.
        let sets = parameter_sets(&value).expect("the parameter sets");
        assert_eq!(sets.len(), 4 + units[0].len() + 4 + units[1].len());
        assert!(sets.starts_with(&[0, 0, 0, 1]), "the start code is missing");

        // A value with nothing in it is nothing.
        assert!(parameter_sets("").is_none());
        assert!(parameter_sets("not base64!").is_none());
    }

    #[test]
    fn the_decoder_reads_a_picture_when_the_parameter_sets_come_first() {
        let mut encoder = H264Encoder::new(WIDTH, HEIGHT, BITRATE, FRAMERATE).expect("the encoder");
        let keyframe = encoder.encode(&test_frame()).expect("the access unit");
        let units = nal_units(&keyframe);

        // The parameter sets on their own — what a peer sends in the
        // SDP and not in the stream.
        let mut sets = Vec::new();
        for unit in &units[..2] {
            sets.extend_from_slice(&[0, 0, 0, 1]);
            sets.extend_from_slice(unit);
        }

        // The picture on its own: the slice of the keyframe, without
        // the parameter sets.
        let mut decoder = H264Decoder::new();
        let mut picture = sets.clone();
        picture.extend_from_slice(&[0, 0, 0, 1]);
        picture.extend_from_slice(&units[2]);
        let decoded = decoder
            .decode(&picture)
            .expect("the picture did not come back");
        assert_eq!(decoded.width, WIDTH);
        assert_eq!(decoded.height, HEIGHT);
    }
}
