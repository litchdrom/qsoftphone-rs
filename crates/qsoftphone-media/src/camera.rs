//! The camera: the devices this machine has, and the frames they give.
//!
//! The camera is the **video source** — the thing the picture comes
//! from — and it is a device of the machine like the microphone and the
//! speaker are. It is opened on the runtime, never on the interface
//! thread (§3, §6): a camera that takes a second to open would freeze
//! the window for a second.
//!
//! On Windows the camera is read through **DirectShow**, the system's
//! own video framework, through the `windows` crate that is already in
//! the tree. The camera is asked for YUY2 — two pixels to every four
//! bytes — and the frames are turned into I420 by the DirectShow
//! module itself.
//!
//! A machine with no camera is not a failure: the list is empty, the
//! panel says so, and the call is an audio call.
//!
//! ## The thread
//!
//! DirectShow's COM objects cannot be moved between threads, so the
//! capture runs on a thread of its own: the thread opens the device,
//! asks for the picture format, and then reads frame after frame. The
//! frames come out through a slot and a signal, and the **newest** one
//! wins — a frame that is still waiting when the next one arrives is
//! dropped, because a picture that is late is not the call any more.

use std::time::Duration;

use crate::frame::VideoFrame;

/// A camera this machine has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDevice {
    /// The name the user reads: *HP TrueVision HD Camera*.
    pub name: String,
    /// The device's own id, which is what the system wants when the
    /// camera is opened.
    pub id: String,
}

/// Why a camera could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraError {
    /// There is no camera by that name.
    ///
    /// The name is the one the user picked, so this says the name.
    NoCamera(String),
    /// The camera was there and would not open.
    ///
    /// A camera that is in use by another program is the usual reason,
    /// and the system's own words are kept: they are more useful than
    /// anything this build could make up.
    Backend(String),
}

impl std::fmt::Display for CameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CameraError::NoCamera(why) => write!(f, "no camera: {why}"),
            CameraError::Backend(why) => write!(f, "the camera: {why}"),
        }
    }
}

impl std::error::Error for CameraError {}

/// The cameras this machine has.
///
/// Empty on a machine with no camera, and on a platform this build
/// cannot ask: a softphone is not a video tool that refuses to start.
pub fn cameras() -> Vec<CameraDevice> {
    platform::cameras()
}

/// A camera that is open and delivering frames.
///
/// The camera runs on a thread of its own: the system's capture call
/// blocks until a frame is ready, and the interface thread must never
/// block on anything.
pub struct Camera {
    inner: platform::Camera,
}

impl Camera {
    /// Open the named camera and start delivering frames.
    ///
    /// `source` is the camera's name — `None` is the first camera the
    /// machine has. `width`, `height` and `framerate` are what the
    /// caller would like; the camera may give something else, and the
    /// frame says what it really is.
    ///
    /// # Errors
    ///
    /// A camera that is not there, or one that would not open. A
    /// camera that is in use by another program is the usual reason.
    pub fn open(
        source: Option<&str>,
        width: u32,
        height: u32,
        framerate: u32,
    ) -> Result<Self, CameraError> {
        Ok(Self {
            inner: platform::Camera::open(source, width, height, framerate)?,
        })
    }

    /// The size of the picture the camera actually gives.
    ///
    /// The camera is asked for a size; it may give another one — a
    /// camera that does not do 480p gives 360p — and this is the size
    /// it settled on. `None` before the camera has said.
    ///
    /// The codec has to be made for **this** size: a codec made for
    /// another one refuses every frame it is given.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.inner.size()
    }

    /// The name of the camera that is open.
    ///
    /// The name the user reads: *HP TrueVision HD Camera*. It is what
    /// the status line says, so the user knows which of the cameras the
    /// picture is coming from.
    pub fn device_name(&self) -> &str {
        self.inner.device_name()
    }

    /// The next frame, waiting up to `timeout` for it.
    ///
    /// The **newest** frame wins: a frame that is still waiting when
    /// the next one arrives is dropped, because a picture that is late
    /// is not the call any more.
    ///
    /// `None` when no frame came in time.
    pub fn next_frame(&self, timeout: Duration) -> Option<VideoFrame> {
        self.inner.next_frame(timeout)
    }

    /// Stop the camera and let go of it.
    ///
    /// The camera is a device of the machine: a program that holds it
    /// open keeps the other programs out.
    pub fn stop(&self) {
        self.inner.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The camera that is there gives frames.
    ///
    /// A machine with no camera passes this test by having no camera:
    /// the point of it is that the camera which **is** there opens and
    /// delivers, and that a frame is a frame — the right size, and
    /// with the right planes.
    #[test]
    fn the_camera_that_is_there_gives_frames() {
        let devices = cameras();
        for device in &devices {
            assert!(!device.name.is_empty(), "a camera with no name");
            assert!(!device.id.is_empty(), "a camera with no id");
        }
        let Some(device) = devices.first() else {
            // No camera on this machine: nothing to prove.
            return;
        };

        // The camera is a device of the machine: another program may
        // be holding it, and a camera that opens but gives no picture
        // is a fact about the machine as much as a fact about the
        // code. It is tried a few times before the test gives up.
        let mut opened = false;
        let mut gave = false;
        for _ in 0..3 {
            let camera = match Camera::open(Some(&device.name), 640, 480, 15) {
                Ok(camera) => {
                    opened = true;
                    camera
                }
                // The camera is there but it is in use by another
                // program. That is a fact about the machine, not a
                // failure of the code.
                Err(CameraError::Backend(reason)) => {
                    tracing::debug!("the camera would not open: {reason}");
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                Err(e) => panic!("the camera would not open: {e}"),
            };

            let Some(frame) = camera.next_frame(Duration::from_secs(10)) else {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            };
            assert!(frame.is_sound(), "the frame's planes do not match its size");
            assert!(frame.width > 0 && frame.height > 0, "the frame has no size");
            // The camera says what it settled on, and the frame it
            // gives is of that size.
            assert_eq!(
                Some((frame.width, frame.height)),
                camera.size(),
                "the camera's size is not the size of its frames"
            );
            camera.stop();
            gave = true;
            break;
        }
        // A camera that never opened is a machine that is using it. A
        // camera that opened and gave nothing is a capture path that is
        // broken.
        assert!(gave || !opened, "the camera opened but gave no picture");
    }
}

/// The camera, on the platform this build runs on.
#[cfg(not(windows))]
mod platform {
    use super::{CameraDevice, CameraError};
    use crate::frame::VideoFrame;
    use std::time::Duration;

    /// The cameras this machine has.
    ///
    /// None: this build asks Windows for them, and Windows is the only
    /// platform the softphone is built for.
    pub fn cameras() -> Vec<CameraDevice> {
        Vec::new()
    }

    /// A camera that is open and delivering frames.
    pub struct Camera;

    impl Camera {
        /// Open the named camera and start delivering frames.
        pub fn open(
            _source: Option<&str>,
            _width: u32,
            _height: u32,
            _framerate: u32,
        ) -> Result<Self, CameraError> {
            Err(CameraError::NoCamera(
                "this build asks Windows for the cameras, and this is not Windows".to_string(),
            ))
        }

        /// The size of the picture the camera actually gives.
        pub fn size(&self) -> Option<(u32, u32)> {
            None
        }

        /// The name of the camera that is open.
        pub fn device_name(&self) -> &str {
            ""
        }

        /// The next frame, waiting up to `timeout` for it.
        pub fn next_frame(&self, _timeout: Duration) -> Option<VideoFrame> {
            None
        }

        /// Stop the camera and let go of it.
        pub fn stop(&self) {}
    }
}

/// The camera, on Windows: DirectShow.
///
/// The work is in the DirectShow module: the devices the machine has,
/// and the camera that is open and delivering frames.
#[cfg(windows)]
mod platform {
    pub use crate::directshow::{Camera, cameras};
}
