//! One frame of video, and the conversions it needs.
//!
//! The format is **I420** — planar YUV 4:2:0: the luma plane, then
//! the two chroma planes, each half as wide and half as high. It is
//! what H.264 wants (RFC 6184 §8.1), what the camera on Windows hands
//! out as NV12 (the same thing, with the two chroma planes interleaved),
//! and what the decoder gives back.
//!
//! The frame is plain data: no locks, no channels, no threads. It is
//! copied where it has to be copied and moved where it can be moved.

/// A frame of video, in I420.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// The width, in pixels.
    pub width: u32,
    /// The height, in pixels.
    pub height: u32,
    /// The luma plane: `width * height` bytes.
    pub y: Vec<u8>,
    /// The blue-difference chroma plane: `(width / 2) * (height / 2)`
    /// bytes.
    pub u: Vec<u8>,
    /// The red-difference chroma plane: `(width / 2) * (height / 2)`
    /// bytes.
    pub v: Vec<u8>,
    /// The frame's time on the video clock, in 90 kHz units.
    ///
    /// The video clock is 90 kHz whatever the frame rate is (RFC 6184
    /// §8.1): 3000 units are a frame at 30 fps, 6000 at 15.
    pub timestamp: u32,
}

impl VideoFrame {
    /// An empty frame of the given size.
    ///
    /// The planes are black — a luma of 16 and a chroma of 128 are
    /// "black" in the studio range, and 0 is black in the full range.
    /// The codec does not care; the picture does.
    pub fn new(width: u32, height: u32) -> Self {
        let luma = (width as usize) * (height as usize);
        let chroma = luma / 4;
        Self {
            width,
            height,
            y: vec![16; luma],
            u: vec![128; chroma],
            v: vec![128; chroma],
            timestamp: 0,
        }
    }

    /// The number of bytes a frame of this size takes.
    pub fn size(width: u32, height: u32) -> usize {
        let luma = (width as usize) * (height as usize);
        luma + luma / 2
    }

    /// Whether the frame is the size it says it is.
    ///
    /// A frame whose planes do not match its size is a frame that
    /// would take the encoder out of bounds, and the check is cheaper
    /// than the crash.
    pub fn is_sound(&self) -> bool {
        let luma = (self.width as usize) * (self.height as usize);
        let chroma = luma / 4;
        self.y.len() == luma && self.u.len() == chroma && self.v.len() == chroma
    }

    /// A frame from NV12 — the camera's own format on Windows.
    ///
    /// NV12 is I420 with the two chroma planes **interleaved**: the
    /// blue-difference byte of a pixel and the red-difference byte of
    /// the same pixel, one after the other. The conversion is a copy of
    /// the luma plane and a de-interleave of the chroma.
    ///
    /// `None` when the data is not the size it says it is: a short
    /// buffer is a camera that was interrupted, and a frame made of
    /// half of it would be a picture of noise.
    pub fn from_nv12(width: u32, height: u32, data: &[u8]) -> Option<Self> {
        let luma = (width as usize) * (height as usize);
        let chroma = luma / 4;
        if data.len() < luma + chroma * 2 {
            return None;
        }
        let mut frame = VideoFrame {
            width,
            height,
            y: data[..luma].to_vec(),
            u: vec![128; chroma],
            v: vec![128; chroma],
            timestamp: 0,
        };
        for i in 0..chroma {
            frame.u[i] = data[luma + i * 2];
            frame.v[i] = data[luma + i * 2 + 1];
        }
        Some(frame)
    }

    /// A frame from I420 — the format the decoder gives back, and the
    /// one a camera may hand out directly.
    ///
    /// I420 is the three planes one after the other: the luma, then the
    /// blue-difference chroma, then the red-difference chroma.
    ///
    /// `None` when the data is not the size it says it is.
    pub fn from_i420(width: u32, height: u32, data: &[u8]) -> Option<Self> {
        let luma = (width as usize) * (height as usize);
        let chroma = luma / 4;
        if data.len() < luma + chroma * 2 {
            return None;
        }
        Some(Self {
            width,
            height,
            y: data[..luma].to_vec(),
            u: data[luma..luma + chroma].to_vec(),
            v: data[luma + chroma..luma + chroma * 2].to_vec(),
            timestamp: 0,
        })
    }

    /// The frame as RGB, three bytes per pixel.
    ///
    /// The interface cannot show a YUV picture: it wants RGB. The
    /// conversion is the one everybody uses — the chroma is lifted to
    /// the full range and the three terms are added — and it is the
    /// same one the colour space of the frame assumes.
    pub fn to_rgb(&self) -> Vec<u8> {
        let pixels = (self.width as usize) * (self.height as usize);
        let mut rgb = Vec::with_capacity(pixels * 3);
        for i in 0..pixels {
            let y = self.y.get(i).copied().unwrap_or(0) as i32;
            let c = i / 2;
            let u = self.u.get(c).copied().unwrap_or(128) as i32 - 128;
            let v = self.v.get(c).copied().unwrap_or(128) as i32 - 128;
            // The studio range: 16 is black and 235 is white.
            let luma = (y - 16) * 255 / 219;
            let r = luma + 359 * v / 256;
            let g = luma - 88 * u / 256 - 183 * v / 256;
            let b = luma + 454 * u / 256;
            rgb.push(r.clamp(0, 255) as u8);
            rgb.push(g.clamp(0, 255) as u8);
            rgb.push(b.clamp(0, 255) as u8);
        }
        rgb
    }

    /// The frame as RGBA, four bytes per pixel.
    ///
    /// This is what `egui` wants: a `ColorImage` is a row of RGBA
    /// pixels, and the texture is made of them.
    pub fn to_rgba(&self) -> Vec<u8> {
        let rgb = self.to_rgb();
        let mut rgba = Vec::with_capacity(rgb.len() / 3 * 4);
        for pixel in rgb.chunks_exact(3) {
            rgba.push(pixel[0]);
            rgba.push(pixel[1]);
            rgba.push(pixel[2]);
            rgba.push(255);
        }
        rgba
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_the_right_size_is_sound() {
        let frame = VideoFrame::new(640, 480);
        assert!(frame.is_sound());
        assert_eq!(frame.y.len(), 640 * 480);
        assert_eq!(frame.u.len(), 640 * 480 / 4);
        assert_eq!(frame.v.len(), 640 * 480 / 4);
    }

    #[test]
    fn a_frame_with_the_wrong_planes_is_not_sound() {
        let mut frame = VideoFrame::new(640, 480);
        frame.y.truncate(10);
        assert!(!frame.is_sound());
    }

    #[test]
    fn nv12_becomes_i420() {
        // A 2x2 picture: four luma bytes, and one chroma sample — the
        // blue-difference byte and the red-difference byte of the same
        // sample, one after the other.
        let mut nv12 = vec![16u8, 32, 128, 129];
        nv12.extend_from_slice(&[100, 200]);
        let frame = VideoFrame::from_nv12(2, 2, &nv12).expect("the frame");
        assert_eq!(frame.y, vec![16, 32, 128, 129]);
        assert_eq!(frame.u, vec![100]);
        assert_eq!(frame.v, vec![200]);
    }

    #[test]
    fn a_short_nv12_buffer_is_no_frame() {
        assert!(VideoFrame::from_nv12(640, 480, &[0; 10]).is_none());
    }

    #[test]
    fn black_is_black_and_white_is_white() {
        let mut frame = VideoFrame::new(2, 2);
        for byte in frame.y.iter_mut() {
            *byte = 235;
        }
        let rgb = frame.to_rgb();
        assert_eq!(&rgb[0..3], &[255, 255, 255]);

        let mut frame = VideoFrame::new(2, 2);
        for byte in frame.y.iter_mut() {
            *byte = 16;
        }
        let rgb = frame.to_rgb();
        assert_eq!(&rgb[0..3], &[0, 0, 0]);
    }

    #[test]
    fn the_rgba_is_the_rgb_with_an_opaque_alpha() {
        let frame = VideoFrame::new(2, 2);
        let rgba = frame.to_rgba();
        assert_eq!(rgba.len(), 2 * 2 * 4);
        assert_eq!(rgba[3], 255);
    }
}
