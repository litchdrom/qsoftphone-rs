//! The camera, on Windows: DirectShow.
//!
//! DirectShow is the system's own video framework — the one the
//! webcam's driver speaks. The camera is enumerated through the
//! device enumerator, opened through its moniker, and read through a
//! **sample grabber**: a filter that sits between the camera and a
//! null renderer and hands out the frames as they arrive.
//!
//! The `windows` crate has bindings for the graph, the filters and the
//! pins, but not for the sample grabber's own two interfaces — they
//! live in `Qedit.h`, which the bindings do not cover. They are
//! written out here, by hand, against the interface the SDK defines.
//!
//! ## The thread
//!
//! DirectShow's COM objects belong to the thread that made them, so
//! the whole capture — the enumeration, the graph, the run — happens
//! on a thread of its own. The frames come out of it through a slot
//! and a signal, and the **newest** one wins: a frame that is still
//! waiting when the next one arrives is dropped, because a picture
//! that is late is not the call any more.
//!
//! ## The picture
//!
//! The camera gives its pictures as **YUY2**: two pixels to every four
//! bytes, the luma of each pixel with the chroma of the pair. I420
//! wants the chroma of every 2x2 block instead, so the conversion is a
//! copy of the luma and an average of the two chroma bytes of each
//! block.
//!
//! The format is the camera's own: it is not negotiated, so a camera
//! that gives something else is refused rather than misread.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::Media::DirectShow::{
    IBaseFilter, ICreateDevEnum, IEnumPins, IGraphBuilder, IMediaControl, IMediaSample, IPin,
    PINDIR_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{AM_MEDIA_TYPE, VIDEOINFOHEADER};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IBindCtx, IMoniker,
};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, w};

use super::{CameraDevice, CameraError};
use crate::frame::VideoFrame;

/// The device enumerator: the object that lists the cameras.
///
/// Windows has more than one name for it, and which of them is
/// registered differs from one build to the next. They are tried in
/// turn and the first one that answers is used.
const DEVICE_ENUMERATORS: [GUID; 3] = [
    GUID::from_u128(0x298c22d8_23b5_11d3_bf23_00c04f68ef5c),
    GUID::from_u128(0x62be5d10_60eb_11d0_bd40_00a0c911ce86),
    GUID::from_u128(0x083863f1_70de_11d0_bd40_00a0c911ce86),
];

/// The category of the video capture devices.
const VIDEO_CAPTURE_CATEGORY: GUID = GUID::from_u128(0x860bb310_5d01_11d0_bd3b_00a0c911ce86);

/// The filter graph: the thing the filters are put into.
const FILTER_GRAPH: GUID = GUID::from_u128(0xe436ebb3_524f_11ce_9f53_0020af0ba770);

/// The filter that hands out the frames.
const SAMPLE_GRABBER: GUID = GUID::from_u128(0xc1f400a0_3f08_11d3_9f0b_006008039e37);

/// The filter that throws the frames away.
const NULL_RENDERER: GUID = GUID::from_u128(0xc1f400a4_3f08_11d3_9f0b_006008039e37);

/// The `ISampleGrabber` interface of the sample grabber.
const IID_ISAMPLE_GRABBER: GUID = GUID::from_u128(0x6b652fff_11fe_4fce_92ad_0266b5d7c78f);

/// The `ISampleGrabberCB` interface the grabber calls.
const IID_ISAMPLE_GRABBER_CB: GUID = GUID::from_u128(0x0579154a_2b53_4994_b0d0_e773148eff85);

/// `IUnknown`, the interface every COM object has.
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

/// YUY2: two pixels to every four bytes.
const MEDIASUBTYPE_YUY2: GUID = GUID::from_u128(0x32595559_0000_0010_8000_00aa00389b71);

/// How long the camera is given to open.
///
/// Opening a device is a slow operation — the driver is loaded, the
/// device is woken up — and this is the time it may take before the
/// caller is told that it did not happen.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long [`Camera::stop`] waits for the camera to be let go of.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// `S_OK`: it worked.
const S_OK: HRESULT = HRESULT(0);

/// `S_FALSE`: it worked, and there is more to say.
const S_FALSE: HRESULT = HRESULT(1);

/// `E_NOINTERFACE`: the object does not have the interface asked for.
const E_NOINTERFACE: HRESULT = HRESULT::from_win32(0x8000_4002);

/// `E_POINTER`: a pointer that may not be null was null.
const E_POINTER: HRESULT = HRESULT::from_win32(0x8000_4003);

/// The cameras this machine has.
pub fn cameras() -> Vec<CameraDevice> {
    com_initialize();
    devices()
        .into_iter()
        .map(|device| CameraDevice {
            name: device.name,
            id: device.id,
        })
        .collect()
}

/// Initialize COM on this thread.
///
/// The result is not an error to act on: COM that is already
/// initialized on the thread is fine, and so is a thread whose
/// apartment was chosen by somebody else.
fn com_initialize() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// One camera the machine has.
struct Device {
    /// The name the user reads.
    name: String,
    /// The device's own id.
    id: String,
    /// The object that opens the device.
    moniker: IMoniker,
}

/// The video devices of the machine.
fn devices() -> Vec<Device> {
    let Some(enumerator) = device_enumerator() else {
        return Vec::new();
    };
    let mut monikers = None;
    if unsafe { enumerator.CreateClassEnumerator(&VIDEO_CAPTURE_CATEGORY, &mut monikers, 0) }
        .is_err()
    {
        return Vec::new();
    }
    let Some(monikers) = monikers else {
        return Vec::new();
    };

    let mut out = Vec::new();
    loop {
        let mut items: [Option<IMoniker>; 1] = [None];
        let mut fetched = 0u32;
        let hr = unsafe { monikers.Next(&mut items, Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 {
            break;
        }
        let Some(moniker) = items[0].clone() else {
            continue;
        };
        let name = friendly_name(&moniker);
        let id = device_id(&moniker);
        out.push(Device { name, id, moniker });
    }
    out
}

/// The device enumerator.
///
/// Windows registers the enumerator under more than one name, and
/// which of them is there differs from one build to the next. They
/// are tried in turn, and the first one that answers is the one that
/// is used.
fn device_enumerator() -> Option<ICreateDevEnum> {
    for clsid in DEVICE_ENUMERATORS {
        let enumerator: Result<ICreateDevEnum, windows::core::Error> =
            unsafe { CoCreateInstance(&clsid, None::<&IUnknown>, CLSCTX_INPROC_SERVER) };
        if let Ok(enumerator) = enumerator {
            return Some(enumerator);
        }
    }
    None
}

/// The name the user reads: *HP TrueVision HD Camera*.
///
/// It is the moniker that holds it — the device's own property bag.
fn friendly_name(moniker: &IMoniker) -> String {
    let Ok(bag) = (unsafe {
        moniker.BindToStorage::<_, _, IPropertyBag>(None::<&IBindCtx>, None::<&IMoniker>)
    }) else {
        return String::new();
    };
    let mut value = VARIANT::default();
    let read = unsafe { bag.Read(PCWSTR(w!("FriendlyName").as_ptr()), &mut value, None) };
    let text = match read {
        Ok(()) => variant_text(&value),
        Err(_) => String::new(),
    };
    // The variant owns a string of its own: it has to be given back.
    unsafe {
        let _ = PropVariantClear((&mut value as *mut VARIANT).cast());
    }
    text
}

/// The text of a variant that holds a string.
fn variant_text(value: &VARIANT) -> String {
    unsafe {
        let inner = &*value.Anonymous.Anonymous;
        if inner.vt != VT_BSTR {
            return String::new();
        }
        let text = &*inner.Anonymous.bstrVal;
        text.to_string()
    }
}

/// The device's own id: the symbolic link the system knows it by.
fn device_id(moniker: &IMoniker) -> String {
    let Ok(name) = (unsafe { moniker.GetDisplayName(None::<&IBindCtx>, None::<&IMoniker>) }) else {
        return String::new();
    };
    let text = unsafe { name.to_string() }.unwrap_or_default();
    if !name.is_null() {
        unsafe { CoTaskMemFree(Some(name.0.cast())) };
    }
    text
}

/// A camera that is open and delivering frames.
pub struct Camera {
    /// The newest frame, and the signal that there is one.
    frame: Arc<(Mutex<Option<VideoFrame>>, Condvar)>,
    /// The flag the capture thread watches.
    stop: Arc<AtomicBool>,
    /// The capture thread, and the signal that it is done.
    worker: Mutex<Option<Worker>>,
    /// The size of the picture the camera settled on.
    size: Option<(u32, u32)>,
    /// The name of the camera that is open.
    name: String,
}

/// The capture thread and the signal that it has let go of the device.
struct Worker {
    /// The thread itself.
    handle: JoinHandle<()>,
    /// Whether the thread is done.
    finished: Arc<(Mutex<bool>, Condvar)>,
}

impl Camera {
    /// Open the named camera and start delivering frames.
    pub fn open(
        source: Option<&str>,
        width: u32,
        height: u32,
        framerate: u32,
    ) -> Result<Self, CameraError> {
        let frame = Arc::new((Mutex::new(None), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new((Mutex::new(false), Condvar::new()));

        let worker_stop = Arc::clone(&stop);
        let worker_frame = Arc::clone(&frame);
        let worker_finished = Arc::clone(&finished);
        let wanted = source.map(|name| name.to_string());

        // The camera is opened on its own thread: DirectShow's objects
        // cannot be moved between threads, and the capture blocks until
        // a frame is ready.
        let (opened, outcome) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("qsoftphone-camera".to_string())
            .spawn(move || {
                capture(
                    wanted.as_deref(),
                    width,
                    height,
                    framerate,
                    &worker_frame,
                    &worker_stop,
                    &opened,
                );
                {
                    let (lock, signal) = &*worker_finished;
                    *lock.lock().expect("finished lock") = true;
                    signal.notify_all();
                }
            })
            .map_err(|e| CameraError::Backend(e.to_string()))?;

        // The camera has to say whether it opened: a machine with no
        // camera is a fact the caller may not guess at. It also says
        // the size of the picture it settled on — the caller asked for
        // one, and the camera may give another.
        match outcome.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok((name, size))) => Ok(Self {
                frame,
                stop,
                worker: Mutex::new(Some(Worker { handle, finished })),
                size,
                name,
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err(CameraError::Backend(
                    "the camera did not open in time".to_string(),
                ))
            }
        }
    }

    /// The size of the picture the camera actually gives.
    ///
    /// The camera is asked for a size; it may give another one — a
    /// camera that does not do 480p gives 360p — and this is the size
    /// it settled on.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.size
    }

    /// The name of the camera that is open.
    ///
    /// The name the user reads: *HP TrueVision HD Camera*.
    pub fn device_name(&self) -> &str {
        &self.name
    }

    /// The next frame, waiting up to `timeout` for it.
    pub fn next_frame(&self, timeout: Duration) -> Option<VideoFrame> {
        let (lock, signal) = &*self.frame;
        let mut guard = lock.lock().expect("frame lock");
        let deadline = Instant::now() + timeout;
        while guard.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next, result) = signal
                .wait_timeout(guard, deadline - now)
                .expect("frame lock");
            guard = next;
            if result.timed_out() && guard.is_none() {
                return None;
            }
        }
        guard.take()
    }

    /// Stop the camera and let go of it.
    ///
    /// The camera is a device of the machine: a program that holds it
    /// open keeps the other programs out.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let worker = self.worker.lock().expect("worker lock").take();
        let Some(worker) = worker else {
            return;
        };
        // The device is let go of by the capture thread, because that
        // is where the graph is. Wait for it to say that it is done.
        let (lock, signal) = &*worker.finished;
        let mut done = lock.lock().expect("finished lock");
        while !*done {
            let (next, result) = signal
                .wait_timeout(done, STOP_TIMEOUT)
                .expect("finished lock");
            done = next;
            if result.timed_out() {
                break;
            }
        }
        let finished = *done;
        drop(done);
        if finished {
            let _ = worker.handle.join();
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the capture thread tells the caller when the camera opens.
///
/// The name of the device, and the size of the picture it settled on —
/// which is not always the size that was asked for.
pub type OpenedCamera = Result<(String, Option<(u32, u32)>), CameraError>;

/// Open the camera, read frames until the caller stops, and let go of
/// it.
///
/// The caller is told through `opened` whether the camera opened: a
/// machine with no camera is a fact it may not guess at. It is also
/// told the size of the picture the camera settled on.
fn capture(
    source: Option<&str>,
    width: u32,
    height: u32,
    framerate: u32,
    frame: &Arc<(Mutex<Option<VideoFrame>>, Condvar)>,
    stop: &AtomicBool,
    opened: &std::sync::mpsc::SyncSender<OpenedCamera>,
) {
    // COM belongs to the thread: the capture thread has its own
    // apartment, and it lets go of it on the way out.
    com_initialize();
    match open_camera(source, width, height, framerate, frame) {
        Ok(running) => {
            // The camera is open: the caller may wait for frames now.
            // The size is the one the graph agreed on, which is not
            // always the one that was asked for.
            let size = *running._sink.size.lock().expect("size lock");
            let _ = opened.send(Ok((running.name.clone(), size)));
            // The frames arrive on the graph's own thread, through the
            // callback. This thread only waits for the caller to stop.
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // The graph is stopped on the thread that made it, and the
            // device is let go of here.
            let _ = unsafe { running.control.Stop() };
            // Wait until the graph has really stopped: no more frames
            // may reach the callback after this.
            let _ = unsafe { running.control.GetState(2000) };
            // The graph and the device are let go of here. The fields
            // go in the order they are written in: the controls, then
            // the graph, then the filters, and the callback after the
            // filter that calls it.
            drop(running);
        }
        Err(e) => {
            let _ = opened.send(Err(e));
        }
    }
    unsafe { CoUninitialize() };
}

/// The graph, running.
///
/// It is kept whole for as long as the camera is open: the filters
/// have to stay alive, and the callback has to outlive the filter
/// that calls it.
struct Running {
    /// The graph's own controls. It is another reference to the graph
    /// itself, so it goes before the graph does.
    control: IMediaControl,
    /// The graph itself. It is dropped before the filters: it holds
    /// them, and the filters hold the callback.
    _graph: IGraphBuilder,
    /// The camera's own filter.
    _source: IBaseFilter,
    /// The filter that hands out the frames.
    _grabber: IBaseFilter,
    /// The filter that throws the frames away.
    _null: IBaseFilter,
    /// The callback the grabber calls. It goes last of the filters:
    /// the grabber calls it, and it has to be there when it does.
    _callback: Box<GrabberCallback>,
    /// Where the frames go.
    _sink: Arc<Sink>,
    /// The name of the camera that is open.
    name: String,
}

/// Open the camera and start the graph.
fn open_camera(
    source: Option<&str>,
    width: u32,
    height: u32,
    framerate: u32,
    frame: &Arc<(Mutex<Option<VideoFrame>>, Condvar)>,
) -> Result<Running, CameraError> {
    let devices = devices();
    if devices.is_empty() {
        return Err(CameraError::NoCamera(
            "this machine has no camera".to_string(),
        ));
    }
    let device = match source {
        Some(name) => devices
            .iter()
            .find(|device| device.name == name)
            .ok_or_else(|| CameraError::NoCamera(name.to_string()))?,
        None => &devices[0],
    };
    tracing::debug!("the camera that is opened is {:?}", device.name);

    // The frames go here. The size is filled in once the graph has
    // said what it negotiated.
    let sink = Arc::new(Sink {
        frame: Arc::clone(frame),
        size: Mutex::new(None),
    });
    // The callback is a COM object of this build's own, and the
    // sample grabber keeps the address of it: it has to live in one
    // place for as long as the graph runs, so it is given a heap
    // address of its own.
    let callback = Box::new(GrabberCallback::new(Arc::clone(&sink)));

    let source_filter: IBaseFilter = unsafe {
        device
            .moniker
            .BindToObject(None::<&IBindCtx>, None::<&IMoniker>)
    }
    .map_err(|e| CameraError::Backend(format!("the camera would not open: {e}")))?;
    let source_pin = output_pin(&source_filter)?;

    let graph: IGraphBuilder =
        unsafe { CoCreateInstance(&FILTER_GRAPH, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| CameraError::Backend(format!("the filter graph would not open: {e}")))?;

    let grabber: IBaseFilter =
        unsafe { CoCreateInstance(&SAMPLE_GRABBER, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| CameraError::Backend(format!("the sample grabber would not open: {e}")))?;
    let null_renderer: IBaseFilter =
        unsafe { CoCreateInstance(&NULL_RENDERER, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| CameraError::Backend(format!("the null renderer would not open: {e}")))?;

    let added = unsafe { graph.AddFilter(&source_filter, PCWSTR::null()) };
    added.map_err(|e| CameraError::Backend(format!("the camera would not join the graph: {e}")))?;
    let added = unsafe { graph.AddFilter(&grabber, PCWSTR(w!("Sample Grabber").as_ptr())) };
    added.map_err(|e| {
        CameraError::Backend(format!("the sample grabber would not join the graph: {e}"))
    })?;
    let added = unsafe { graph.AddFilter(&null_renderer, PCWSTR(w!("Null Renderer").as_ptr())) };
    added.map_err(|e| {
        CameraError::Backend(format!("the null renderer would not join the graph: {e}"))
    })?;

    // The wires: camera -> sample grabber -> null renderer.
    let grabber_in = input_pin(&grabber)?;
    let grabber_out = output_pin(&grabber)?;
    let null_in = input_pin(&null_renderer)?;
    let connected = unsafe { graph.ConnectDirect(&source_pin, &grabber_in, None) };
    connected
        .map_err(|e| CameraError::Backend(format!("the camera would not be connected: {e}")))?;
    let connected = unsafe { graph.ConnectDirect(&grabber_out, &null_in, None) };
    connected
        .map_err(|e| CameraError::Backend(format!("the camera would not be connected: {e}")))?;

    let (size, format) = picture_format(&source_pin)?;
    if format != MEDIASUBTYPE_YUY2 {
        return Err(CameraError::Backend(
            "the camera gives a picture this build cannot read (it is not YUY2)".to_string(),
        ));
    }
    if size.0 == 0 || size.1 == 0 || size.0 % 2 != 0 || size.1 % 2 != 0 {
        return Err(CameraError::Backend(format!(
            "the camera gives a picture of {}x{}, which is not a size this build can read",
            size.0, size.1
        )));
    }
    *sink.size.lock().expect("size lock") = Some(size);

    // The callback is the way the frames come out.
    callback.attach(&grabber)?;

    let control: IMediaControl = graph
        .cast::<IMediaControl>()
        .map_err(|e| CameraError::Backend(format!("the graph would not start: {e}")))?;
    match unsafe { control.Run() } {
        Ok(()) => {}
        // The graph is not running yet: it says so in a moment.
        Err(e) if e.code() == S_FALSE => {
            let _ = unsafe { control.GetState(1000) };
        }
        Err(e) => {
            return Err(CameraError::Backend(format!(
                "the camera would not start: {e}"
            )));
        }
    }
    tracing::debug!("the camera gives {size:?} of YUY2, asked for {width}x{height} at {framerate}");

    Ok(Running {
        _graph: graph,
        _source: source_filter,
        _grabber: grabber,
        _null: null_renderer,
        _callback: callback,
        control,
        _sink: sink,
        name: device.name.clone(),
    })
}

/// The first output pin of a filter.
fn output_pin(filter: &IBaseFilter) -> Result<IPin, CameraError> {
    let pins: IEnumPins =
        unsafe { filter.EnumPins() }.map_err(|e| CameraError::Backend(e.to_string()))?;
    loop {
        let mut items: [Option<IPin>; 1] = [None];
        let mut fetched = 0u32;
        let hr = unsafe { pins.Next(&mut items, Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 {
            break;
        }
        let Some(pin) = items[0].clone() else {
            continue;
        };
        if unsafe { pin.QueryDirection() }.ok() == Some(PINDIR_OUTPUT) {
            return Ok(pin);
        }
    }
    Err(CameraError::Backend(
        "the camera has no output pin".to_string(),
    ))
}

/// The first input pin of a filter.
fn input_pin(filter: &IBaseFilter) -> Result<IPin, CameraError> {
    let pins: IEnumPins =
        unsafe { filter.EnumPins() }.map_err(|e| CameraError::Backend(e.to_string()))?;
    loop {
        let mut items: [Option<IPin>; 1] = [None];
        let mut fetched = 0u32;
        let hr = unsafe { pins.Next(&mut items, Some(&mut fetched)) };
        if hr.is_err() || fetched == 0 {
            break;
        }
        let Some(pin) = items[0].clone() else {
            continue;
        };
        if unsafe { pin.QueryDirection() }.ok() != Some(PINDIR_OUTPUT) {
            return Ok(pin);
        }
    }
    Err(CameraError::Backend(
        "the filter has no input pin".to_string(),
    ))
}

/// The size and the format of the picture the camera agreed to give.
fn picture_format(pin: &IPin) -> Result<((u32, u32), GUID), CameraError> {
    let mut media_type = AM_MEDIA_TYPE::default();
    unsafe { pin.ConnectionMediaType(&mut media_type) }
        .map_err(|e| CameraError::Backend(format!("the camera's picture is unknown: {e}")))?;
    let mut size = (0u32, 0u32);
    if !media_type.pbFormat.is_null() {
        let header = unsafe { &*(media_type.pbFormat as *const VIDEOINFOHEADER) };
        size = header_size(&header.bmiHeader);
        unsafe { CoTaskMemFree(Some(media_type.pbFormat.cast())) };
    }
    // The unknown the type carries is ours to let go of.
    let unknown = unsafe { std::mem::ManuallyDrop::take(&mut media_type.pUnk) };
    drop(unknown);
    Ok((size, media_type.subtype))
}

/// The size a bitmap header says.
fn header_size(header: &BITMAPINFOHEADER) -> (u32, u32) {
    (
        header.biWidth.unsigned_abs(),
        header.biHeight.unsigned_abs(),
    )
}

/// Where the frames go.
struct Sink {
    /// The newest frame, and the signal that there is one.
    frame: Arc<(Mutex<Option<VideoFrame>>, Condvar)>,
    /// The size of the pictures, once the graph has said what they are.
    size: Mutex<Option<(u32, u32)>>,
}

/// The object the sample grabber calls when a frame arrives.
///
/// It is a COM object of this build's own: the `windows` crate does
/// not have the sample grabber's callback interface, so it is written
/// out here.
#[repr(C)]
struct GrabberCallback {
    /// The vtable. It is the first thing in the object, so that the
    /// COM pointer and the object are the same address: the caller
    /// reads the vtable from there.
    vtbl: *const GrabberCallbackVtbl,
    /// Where the frames go.
    sink: Arc<Sink>,
    /// How many holders there are.
    refs: AtomicU32,
}

impl Drop for GrabberCallback {
    fn drop(&mut self) {
        // The vtable is the first thing in the object, and the caller
        // has found it there to get this far.
        debug_assert!(!self.vtbl.is_null());
    }
}

/// The vtable of [`GrabberCallback`].
#[repr(C)]
struct GrabberCallbackVtbl {
    /// `IUnknown`.
    base: windows::core::IUnknown_Vtbl,
    /// `SampleCB`: the whole sample.
    sample: unsafe extern "system" fn(*mut c_void, f64, *mut c_void) -> HRESULT,
    /// `BufferCB`: the picture, and nothing else.
    buffer: unsafe extern "system" fn(*mut c_void, f64, *mut u8, i32) -> HRESULT,
}

/// The vtable every instance of the callback uses.
static GRABBER_CALLBACK_VTBL: GrabberCallbackVtbl = GrabberCallbackVtbl {
    base: windows::core::IUnknown_Vtbl {
        QueryInterface: query_interface,
        AddRef: add_ref,
        Release: release,
    },
    sample: on_sample,
    buffer: on_buffer,
};

impl GrabberCallback {
    /// A callback that hands the frames to the sink.
    fn new(sink: Arc<Sink>) -> Self {
        Self {
            vtbl: &GRABBER_CALLBACK_VTBL,
            sink,
            refs: AtomicU32::new(1),
        }
    }

    /// The COM pointer to this object.
    fn as_ptr(&self) -> *mut c_void {
        self as *const GrabberCallback as *mut c_void
    }
    /// Tell the sample grabber to call this object.
    fn attach(&self, grabber: &IBaseFilter) -> Result<(), CameraError> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { grabber.query(&IID_ISAMPLE_GRABBER, &mut raw) };
        if hr.is_err() || raw.is_null() {
            return Err(CameraError::Backend(format!(
                "the sample grabber would not give its frames: {hr:?}"
            )));
        }
        // The interface pointer is ours to give back.
        let grabber: IUnknown = unsafe { IUnknown::from_raw(raw) };
        // The vtable pointer is the first thing in the interface.
        let vtbl = unsafe { &*(*(grabber.as_raw() as *const *const ISampleGrabberVtbl)) };
        // Zero: the callback is `SampleCB`, the whole sample.
        let hr = unsafe { (vtbl.set_callback)(grabber.as_raw(), self.as_ptr(), 0) };
        if hr != S_OK {
            return Err(CameraError::Backend(format!(
                "the sample grabber would not take the frames: {hr:?}"
            )));
        }
        Ok(())
    }
}

/// The vtable of `ISampleGrabber`.
///
/// The order is the one `Qedit.h` gives: `SetOneShot`,
/// `SetMediaType`, `GetConnectedMediaType`, `SetBufferSamples`,
/// `GetCurrentBuffer`, `GetCurrentSample`, `SetCallback`.
#[repr(C)]
struct ISampleGrabberVtbl {
    /// `IUnknown`.
    base: windows::core::IUnknown_Vtbl,
    /// `SetOneShot`.
    set_one_shot: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    /// `SetMediaType`.
    set_media_type: unsafe extern "system" fn(*mut c_void, *const c_void) -> HRESULT,
    /// `GetConnectedMediaType`.
    get_connected_media_type: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    /// `SetBufferSamples`.
    set_buffer_samples: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT,
    /// `GetCurrentBuffer`.
    get_current_buffer: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> HRESULT,
    /// `GetCurrentSample`.
    get_current_sample: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    /// `SetCallback`.
    set_callback: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> HRESULT,
}

/// `QueryInterface` of the callback.
unsafe extern "system" fn query_interface(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { *out = std::ptr::null_mut() };
    if this.is_null() || iid.is_null() {
        return E_NOINTERFACE;
    }
    let iid = unsafe { *iid };
    if iid == IID_IUNKNOWN || iid == IID_ISAMPLE_GRABBER_CB {
        unsafe { *out = this };
        unsafe { add_ref(this) };
        return S_OK;
    }
    E_NOINTERFACE
}

/// `AddRef` of the callback.
unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let callback = unsafe { &*(this as *const GrabberCallback) };
    callback.refs.fetch_add(1, Ordering::Relaxed) + 1
}

/// `Release` of the callback.
///
/// The memory is the Rust object's, so nothing is freed here: the
/// object goes when the capture thread lets it go.
unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    let callback = unsafe { &*(this as *const GrabberCallback) };
    callback.refs.fetch_sub(1, Ordering::Relaxed) - 1
}

/// `SampleCB` of the callback: a frame has arrived.
unsafe extern "system" fn on_sample(this: *mut c_void, _time: f64, sample: *mut c_void) -> HRESULT {
    if this.is_null() || sample.is_null() {
        return S_OK;
    }
    let callback = unsafe { &*(this as *const GrabberCallback) };
    // A panic may not cross the boundary back into DirectShow.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        callback.deliver(sample);
    }));
    S_OK
}

/// `BufferCB` of the callback.
///
/// It is never asked for: the grabber is told to call `SampleCB`,
/// which brings the picture and its format together.
unsafe extern "system" fn on_buffer(
    _this: *mut c_void,
    _time: f64,
    _buffer: *mut u8,
    _length: i32,
) -> HRESULT {
    S_OK
}

impl GrabberCallback {
    /// Take a frame out of the sample and hand it over.
    fn deliver(&self, sample: *mut c_void) {
        let Some(sample) = (unsafe { IMediaSample::from_raw_borrowed(&sample) }) else {
            return;
        };
        let Some(size) = *self.sink.size.lock().expect("size lock") else {
            return;
        };
        let Ok(pointer) = (unsafe { sample.GetPointer() }) else {
            return;
        };
        if pointer.is_null() {
            return;
        }
        // The size of a YUY2 picture is its own: two bytes to every
        // pixel. The sample's own `GetSize` is not asked for — the
        // `windows` crate leaves the size out of that call, and the
        // camera's driver would then write it nowhere.
        let length = (size.0 as usize) * (size.1 as usize) * 2;
        let data = unsafe { std::slice::from_raw_parts(pointer, length) };
        let Some(frame) = yuy2_to_i420(size.0, size.1, data) else {
            return;
        };
        let (lock, signal) = &*self.sink.frame;
        *lock.lock().expect("frame lock") = Some(frame);
        signal.notify_all();
    }
}

/// A YUY2 picture as an I420 frame.
///
/// YUY2 is two pixels to every four bytes: the luma of each pixel,
/// then the blue-difference and the red-difference of the pair. I420
/// wants the luma of every pixel and the chroma of every 2x2 block, so
/// the chroma of the block is the average of the two bytes that carry
/// it.
fn yuy2_to_i420(width: u32, height: u32, data: &[u8]) -> Option<VideoFrame> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return None;
    }
    if data.len() < w * h * 2 {
        return None;
    }
    let mut frame = VideoFrame::new(width, height);

    // The luma: every other byte.
    for row in 0..h {
        let source = row * w * 2;
        let target = row * w;
        for column in 0..w {
            frame.y[target + column] = data[source + column * 2];
        }
    }

    // The chroma: one sample for every 2x2 block.
    let chroma_width = w / 2;
    for row in 0..h / 2 {
        let top = row * 2 * w * 2;
        let bottom = top + w * 2;
        for column in 0..chroma_width {
            let upper = top + column * 4;
            let lower = bottom + column * 4;
            let blue = (data[upper + 1] as u16 + data[lower + 1] as u16) / 2;
            let red = (data[upper + 3] as u16 + data[lower + 3] as u16) / 2;
            let index = row * chroma_width + column;
            frame.u[index] = blue as u8;
            frame.v[index] = red as u8;
        }
    }
    Some(frame)
}
