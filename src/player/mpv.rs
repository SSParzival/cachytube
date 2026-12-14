//! Minimal dynamic binding to libmpv (client API + software render API).
//! libmpv-2.dll is loaded at runtime so no import library is required.
#![allow(non_camel_case_types)]
use anyhow::{Result, anyhow};
use libloading::Library;
use parking_lot::{Condvar, Mutex};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

type mpv_handle = c_void;
type mpv_render_context = c_void;

#[repr(C)]
struct mpv_render_param {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_event_property {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct mpv_event_log_message {
    prefix: *const c_char,
    #[allow(dead_code)] // C layout: only errors are requested
    level: *const c_char,
    text: *const c_char,
}

#[repr(C)]
struct mpv_event_end_file {
    reason: c_int,
    error: c_int,
}

const MPV_FORMAT_STRING: c_int = 1;
const MPV_FORMAT_FLAG: c_int = 3;
const MPV_FORMAT_DOUBLE: c_int = 5;

const EV_SHUTDOWN: c_int = 1;
const EV_LOG_MESSAGE: c_int = 2;
const EV_COMMAND_REPLY: c_int = 5;
const EV_END_FILE: c_int = 7;
const EV_FILE_LOADED: c_int = 8;
const EV_PROPERTY_CHANGE: c_int = 22;
const EV_PLAYBACK_RESTART: c_int = 21;

const RP_API_TYPE: c_int = 1;
const RP_BLOCK_FOR_TARGET_TIME: c_int = 12;
const RP_SKIP_RENDERING: c_int = 13;
const RP_SW_SIZE: c_int = 17;
const RP_SW_FORMAT: c_int = 18;
const RP_SW_STRIDE: c_int = 19;
const RP_SW_POINTER: c_int = 20;
const RENDER_UPDATE_FRAME: u64 = 1;

struct Fns {
    create: unsafe extern "C" fn() -> *mut mpv_handle,
    initialize: unsafe extern "C" fn(*mut mpv_handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut mpv_handle),
    set_option_string: unsafe extern "C" fn(*mut mpv_handle, *const c_char, *const c_char) -> c_int,
    set_property_async: unsafe extern "C" fn(*mut mpv_handle, u64, *const c_char, c_int, *mut c_void) -> c_int,
    get_property: unsafe extern "C" fn(*mut mpv_handle, *const c_char, c_int, *mut c_void) -> c_int,
    command: unsafe extern "C" fn(*mut mpv_handle, *mut *const c_char) -> c_int,
    command_async: unsafe extern "C" fn(*mut mpv_handle, u64, *mut *const c_char) -> c_int,
    observe_property: unsafe extern "C" fn(*mut mpv_handle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(*mut mpv_handle, f64) -> *mut mpv_event,
    wakeup: unsafe extern "C" fn(*mut mpv_handle),
    free: unsafe extern "C" fn(*mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    request_log_messages: unsafe extern "C" fn(*mut mpv_handle, *const c_char) -> c_int,
    rc_create: unsafe extern "C" fn(*mut *mut mpv_render_context, *mut mpv_handle, *mut mpv_render_param) -> c_int,
    rc_set_update_callback:
        unsafe extern "C" fn(*mut mpv_render_context, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
    rc_update: unsafe extern "C" fn(*mut mpv_render_context) -> u64,
    rc_render: unsafe extern "C" fn(*mut mpv_render_context, *mut mpv_render_param) -> c_int,
    rc_free: unsafe extern "C" fn(*mut mpv_render_context),
}

fn lib() -> Result<&'static (Library, Fns)> {
    static LIB: std::sync::OnceLock<Result<(Library, Fns), String>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| unsafe {
        #[cfg(windows)]
        preload_vulkan_loader();
        let mut candidates: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                candidates.push(d.join("libmpv-2.dll"));
                candidates.push(d.join("mpv-2.dll"));
                // the AppImage carries its own libmpv in usr/lib, next to usr/bin
                #[cfg(target_os = "linux")]
                for name in ["libmpv.so.2", "libmpv.so.1"] {
                    let p = d.join("../lib").join(name);
                    if p.is_file() {
                        candidates.push(p);
                    }
                }
            }
        }
        #[cfg(windows)]
        candidates.push(std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/third_party/mpv/libmpv-2.dll")));
        candidates.push("libmpv-2.dll".into());
        candidates.push("mpv-2.dll".into());
        candidates.push("libmpv.so.2".into());
        // older distributions (Ubuntu 22.04, Debian 11) ship the same API as .so.1
        candidates.push("libmpv.so.1".into());
        candidates.push("libmpv.so".into());
        candidates.push("libmpv.2.dylib".into());
        let mut last_err = String::from("libmpv not found");
        // the error from a copy that is there but won't load says more than
        // "not found" from the names tried after it
        let mut first_real_err: Option<String> = None;
        for c in candidates {
            match Library::new(&c) {
                Ok(l) => {
                    macro_rules! sym {
                        ($n:literal) => {
                            *l.get(concat!($n, "\0").as_bytes()).map_err(|e| e.to_string())?
                        };
                    }
                    let fns = Fns {
                        create: sym!("mpv_create"),
                        initialize: sym!("mpv_initialize"),
                        terminate_destroy: sym!("mpv_terminate_destroy"),
                        set_option_string: sym!("mpv_set_option_string"),
                        set_property_async: sym!("mpv_set_property_async"),
                        get_property: sym!("mpv_get_property"),
                        command: sym!("mpv_command"),
                        command_async: sym!("mpv_command_async"),
                        observe_property: sym!("mpv_observe_property"),
                        wait_event: sym!("mpv_wait_event"),
                        wakeup: sym!("mpv_wakeup"),
                        free: sym!("mpv_free"),
                        error_string: sym!("mpv_error_string"),
                        request_log_messages: sym!("mpv_request_log_messages"),
                        rc_create: sym!("mpv_render_context_create"),
                        rc_set_update_callback: sym!("mpv_render_context_set_update_callback"),
                        rc_update: sym!("mpv_render_context_update"),
                        rc_render: sym!("mpv_render_context_render"),
                        rc_free: sym!("mpv_render_context_free"),
                    };
                    return Ok((l, fns));
                }
                Err(e) => {
                    last_err = format!("{}: {e}", c.display());
                    if first_real_err.is_none() && c.is_absolute() && c.is_file() {
                        first_real_err = Some(last_err.clone());
                    }
                }
            }
        }
        Err(first_real_err.unwrap_or(last_err))
    })
    .as_ref()
    .map_err(|e| anyhow!("{e}"))
}

/// libmpv-2.dll links against vulkan-1.dll, which Windows only has when the GPU
/// driver installed it (not with older Intel graphics such as HD 4000, or in
/// some VMs). Without it libmpv fails to load at all, even though playback here
/// never uses Vulkan. The app ships the Khronos loader in a sub-folder and loads
/// it only when the system has none; once a module named vulkan-1.dll is loaded,
/// Windows uses it to satisfy libmpv's import.
#[cfg(windows)]
unsafe fn preload_vulkan_loader() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    // system copy (System32), never one from the current directory
    let sys = std::env::var_os("SystemRoot")
        .map(|r| std::path::PathBuf::from(r).join("System32").join("vulkan-1.dll"))
        .filter(|p| p.is_file());
    if sys.is_some() {
        return;
    }
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) else { return };
    for p in [dir.join("vulkan").join("vulkan-1.dll"), std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/third_party/vulkan/vulkan-1.dll"))] {
        if p.is_file() {
            if let Ok(l) = unsafe { Library::new(&p) } {
                // stays loaded for the life of the process
                std::mem::forget(l);
                return;
            }
        }
    }
}

pub fn available() -> bool {
    lib().is_ok()
}

#[derive(Clone, Debug)]
pub enum MpvEvent {
    FileLoaded,
    PlaybackRestart,
    EndFile { eof: bool, error: Option<String> },
    /// an async command mpv refused (bad arguments, nothing loaded...): its arguments and why
    CommandFailed { args: Vec<String>, error: String },
    Prop(&'static str, PropValue),
    Frame,
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum PropValue {
    Double(f64),
    Flag(bool),
    Str(String),
}

const OBSERVED: &[(&str, c_int)] = &[
    ("time-pos", MPV_FORMAT_DOUBLE),
    ("duration", MPV_FORMAT_DOUBLE),
    ("pause", MPV_FORMAT_FLAG),
    ("eof-reached", MPV_FORMAT_FLAG),
    ("paused-for-cache", MPV_FORMAT_FLAG),
    ("seeking", MPV_FORMAT_FLAG),
    ("demuxer-cache-time", MPV_FORMAT_DOUBLE),
    ("speed", MPV_FORMAT_DOUBLE),
    ("volume", MPV_FORMAT_DOUBLE),
    ("mute", MPV_FORMAT_FLAG),
    ("dwidth", MPV_FORMAT_DOUBLE),
    ("dheight", MPV_FORMAT_DOUBLE),
    ("core-idle", MPV_FORMAT_FLAG),
    ("container-fps", MPV_FORMAT_DOUBLE),
];

struct Handle(*mut mpv_handle);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

struct RenderCtx(*mut mpv_render_context);
unsafe impl Send for RenderCtx {}

/// A rendered video frame (BGRA, alpha forced to 255).
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    pub serial: u64,
}

/// Renders only frames the window can show. After a frame is handed over, the next one
/// waits until the player paints again; a minimized or hidden window stops painting, so
/// mpv's software render and the frame upload (most of the playback CPU) stop with it
/// while audio keeps playing. Painting again redraws the frame that was skipped.
struct FrameGate {
    painted: AtomicBool,
    skipped: AtomicBool,
}

impl FrameGate {
    fn new() -> Self {
        Self { painted: AtomicBool::new(true), skipped: AtomicBool::new(false) }
    }

    /// Render thread: whether to render this update. `skipped` is set before `painted` is
    /// read, so a paint landing in between always sees it and asks for a redraw.
    fn admit(&self, forced: bool) -> bool {
        self.skipped.store(true, Ordering::SeqCst);
        let painted = self.painted.swap(false, Ordering::SeqCst);
        if forced || painted {
            self.skipped.store(false, Ordering::SeqCst);
            return true;
        }
        false
    }

    /// Render thread: restores the paint credit if a render failed before emitting a frame,
    /// so subsequent updates are never blocked waiting for a paint that will not happen.
    fn restore_painted(&self) {
        self.painted.store(true, Ordering::SeqCst);
    }

    /// UI thread, on every paint: true when a frame was skipped and must be redrawn.
    fn mark_painted(&self) -> bool {
        self.painted.store(true, Ordering::SeqCst);
        self.skipped.swap(false, Ordering::SeqCst)
    }
}

struct RenderShared {
    gate: FrameGate,
    wake: Mutex<bool>,
    cv: Condvar,
    target: Mutex<(u32, u32)>,
    frame: Mutex<Option<VideoFrame>>,
    serial: AtomicU64,
    stop: AtomicBool,
    force: AtomicBool,
    /// free the render buffer (the player is parked; it is rebuilt on the next frame)
    release: AtomicBool,
}

/// Arguments of async commands still waiting for mpv's reply, by reply id.
type Pending = Mutex<std::collections::HashMap<u64, Vec<String>>>;

pub struct Mpv {
    h: Arc<Handle>,
    render: Arc<RenderShared>,
    pending: Arc<Pending>,
    next_reply: AtomicU64,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

unsafe extern "C" fn on_render_update(ctx: *mut c_void) {
    let shared = unsafe { &*(ctx as *const RenderShared) };
    let mut w = shared.wake.lock();
    *w = true;
    shared.cv.notify_one();
}


impl Mpv {
    /// Creates a player. `events` receives property changes and frame notifications.
    pub fn new(options: &[(&str, &str)], events: impl Fn(MpvEvent) + Send + Sync + 'static) -> Result<Arc<Self>> {
        let (_, f) = lib()?;
        let events = Arc::new(events);
        unsafe {
            let h = (f.create)();
            if h.is_null() {
                return Err(anyhow!("mpv_create failed"));
            }
            for (k, v) in options {
                let (ck, cv) = (CString::new(*k)?, CString::new(*v)?);
                let rc = (f.set_option_string)(h, ck.as_ptr(), cv.as_ptr());
                if rc < 0 {
                    // the player still starts; the option's default is used instead
                    eprintln!("[mpv] option {k}={v} rejected: {}", err_str(rc));
                }
            }
            let rc = (f.initialize)(h);
            if rc < 0 {
                (f.terminate_destroy)(h);
                return Err(anyhow!("mpv_initialize failed: {}", err_str(rc)));
            }
            // mpv's own errors (network, demuxer, decoder, audio output) reach stderr
            (f.request_log_messages)(h, c"error".as_ptr());
            for (i, (name, fmt)) in OBSERVED.iter().enumerate() {
                let n = CString::new(*name)?;
                (f.observe_property)(h, i as u64, n.as_ptr(), *fmt);
            }
            let render = Arc::new(RenderShared {
                gate: FrameGate::new(),
                wake: Mutex::new(false),
                cv: Condvar::new(),
                target: Mutex::new((640, 360)),
                frame: Mutex::new(None),
                serial: AtomicU64::new(0),
                stop: AtomicBool::new(false),
                force: AtomicBool::new(false),
                release: AtomicBool::new(false),
            });
            // render context
            let api = CString::new("sw")?;
            let mut params = [
                mpv_render_param { kind: RP_API_TYPE, data: api.as_ptr() as *mut c_void },
                mpv_render_param { kind: 0, data: std::ptr::null_mut() },
            ];
            let mut rctx: *mut mpv_render_context = std::ptr::null_mut();
            let rc = (f.rc_create)(&mut rctx, h, params.as_mut_ptr());
            if rc < 0 {
                (f.terminate_destroy)(h);
                return Err(anyhow!("render context: {}", err_str(rc)));
            }
            (f.rc_set_update_callback)(rctx, Some(on_render_update), Arc::as_ptr(&render) as *mut c_void);

            let handle = Arc::new(Handle(h));
            let pending: Arc<Pending> = Arc::default();
            let mpv = Arc::new(Mpv {
                h: handle.clone(),
                render: render.clone(),
                pending: pending.clone(),
                next_reply: AtomicU64::new(1),
                threads: Mutex::new(Vec::new()),
            });

            // event thread
            let ev_handle = handle.clone();
            let ev_cb = events.clone();
            let t1 = std::thread::Builder::new().name("mpv-events".into()).spawn(move || {
                let (_, f) = lib().unwrap();
                loop {
                    let e = (f.wait_event)(ev_handle.0, -1.0);
                    if e.is_null() {
                        continue;
                    }
                    let e = &*e;
                    match e.event_id {
                        0 => {}
                        EV_SHUTDOWN => {
                            ev_cb(MpvEvent::Shutdown);
                            break;
                        }
                        EV_LOG_MESSAGE => {
                            let m = &*(e.data as *const mpv_event_log_message);
                            let text = |p: *const c_char| if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
                            eprintln!("[mpv] {}: {}", text(m.prefix), text(m.text).trim_end());
                        }
                        EV_COMMAND_REPLY => {
                            let args = pending.lock().remove(&e.reply_userdata);
                            if let (Some(args), true) = (args, e.error < 0) {
                                ev_cb(MpvEvent::CommandFailed { args, error: err_str(e.error) });
                            }
                        }
                        EV_FILE_LOADED => ev_cb(MpvEvent::FileLoaded),
                        EV_PLAYBACK_RESTART => ev_cb(MpvEvent::PlaybackRestart),
                        EV_END_FILE => {
                            let d = &*(e.data as *const mpv_event_end_file);
                            // reason: 0 eof, 2 stop, 3 quit, 4 error, 5 redirect
                            ev_cb(MpvEvent::EndFile {
                                eof: d.reason == 0,
                                error: (d.reason == 4).then(|| err_str(d.error)),
                            });
                        }
                        EV_PROPERTY_CHANGE => {
                            let p = &*(e.data as *const mpv_event_property);
                            let idx = e.reply_userdata as usize;
                            if idx < OBSERVED.len() && !p.data.is_null() {
                                let name = OBSERVED[idx].0;
                                let val = match p.format {
                                    MPV_FORMAT_DOUBLE => Some(PropValue::Double(*(p.data as *const f64))),
                                    MPV_FORMAT_FLAG => Some(PropValue::Flag(*(p.data as *const c_int) != 0)),
                                    MPV_FORMAT_STRING => {
                                        let s = *(p.data as *const *const c_char);
                                        (!s.is_null()).then(|| PropValue::Str(CStr::from_ptr(s).to_string_lossy().into_owned()))
                                    }
                                    _ => None,
                                };
                                if let Some(v) = val {
                                    ev_cb(MpvEvent::Prop(name, v));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })?;

            // render thread
            let r = render.clone();
            let frame_cb = events.clone();
            let rc_ptr = RenderCtx(rctx);
            let t2 = std::thread::Builder::new().name("mpv-render".into()).spawn(move || {
                let rc_ptr = rc_ptr;
                let (_, f) = lib().unwrap();
                // mpv draws straight into the frame handed to the UI: "bgra" comes out with
                // opaque alpha, so no second pass over a multi-megabyte frame is needed. A
                // libmpv that refuses it gets "bgr0", whose padding byte is set here.
                let mut fmt = c"bgra";
                loop {
                    {
                        let mut w = r.wake.lock();
                        while !*w && !r.stop.load(Ordering::Relaxed) {
                            r.cv.wait(&mut w);
                        }
                        *w = false;
                    }
                    if r.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if r.release.swap(false, Ordering::Relaxed) {
                        *r.frame.lock() = None;
                    }
                    let flags = (f.rc_update)(rc_ptr.0);
                    let forced = r.force.swap(false, Ordering::Relaxed);
                    if flags & RENDER_UPDATE_FRAME == 0 && !forced {
                        continue;
                    }
                    if !r.gate.admit(forced) {
                        if flags & RENDER_UPDATE_FRAME != 0 {
                            // Consume the frame without running libswscale: ignoring a pending
                            // update stalls vo_libmpv (~300 ms timeouts) and causes A/V desync
                            // while the window is minimized or occluded.
                            let mut skip: c_int = 1;
                            let mut no_block: c_int = 0;
                            let mut params = [
                                mpv_render_param { kind: RP_SKIP_RENDERING, data: &mut skip as *mut c_int as *mut c_void },
                                mpv_render_param { kind: RP_BLOCK_FOR_TARGET_TIME, data: &mut no_block as *mut c_int as *mut c_void },
                                mpv_render_param { kind: 0, data: std::ptr::null_mut() },
                            ];
                            let _ = (f.rc_render)(rc_ptr.0, params.as_mut_ptr());
                        }
                        continue;
                    }
                    let (tw, th) = *r.target.lock();
                    // 16-pixel rows keep the stride a multiple of 64 bytes
                    let w = ((tw.max(16) + 15) / 16) * 16;
                    let h = th.max(16);
                    let stride = w as usize * 4;
                    let bytes = stride * h as usize;
                    // a frame the UI never picked up gives its buffer back; mpv writes every
                    // byte (picture and bars), so a fresh one is never zero-filled first
                    let mut data = r.frame.lock().take().map(|f| f.data).filter(|d| d.capacity() >= bytes).unwrap_or_default();
                    data.clear();
                    data.reserve_exact(bytes);
                    let mut size = [w as c_int, h as c_int];
                    let mut stride_v: usize = stride;
                    let mut no_block: c_int = 0;
                    let mut params = [
                        mpv_render_param { kind: RP_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
                        mpv_render_param { kind: RP_SW_FORMAT, data: fmt.as_ptr() as *mut c_void },
                        mpv_render_param { kind: RP_SW_STRIDE, data: &mut stride_v as *mut usize as *mut c_void },
                        mpv_render_param { kind: RP_SW_POINTER, data: data.as_mut_ptr() as *mut c_void },
                        mpv_render_param { kind: RP_BLOCK_FOR_TARGET_TIME, data: &mut no_block as *mut c_int as *mut c_void },
                        mpv_render_param { kind: 0, data: std::ptr::null_mut() },
                    ];
                    let t0 = std::time::Instant::now();
                    let rc = (f.rc_render)(rc_ptr.0, params.as_mut_ptr());
                    crate::perf::add(&crate::perf::MPV_RENDER_US, t0.elapsed().as_micros() as u64);
                    crate::perf::add(&crate::perf::MPV_FRAMES, 1);
                    if rc < 0 {
                        if fmt == c"bgra" {
                            fmt = c"bgr0";
                            r.force.store(true, Ordering::Relaxed);
                            *r.wake.lock() = true;
                        } else {
                            eprintln!("[mpv] render failed: {}", err_str(rc));
                        }
                        r.gate.restore_painted();
                        continue;
                    }
                    // SAFETY: mpv wrote all `bytes` bytes (h rows of `stride` bytes)
                    data.set_len(bytes);
                    if fmt == c"bgr0" {
                        let opaque = u32::from_ne_bytes([0, 0, 0, 0xFF]);
                        for px in data.chunks_exact_mut(4) {
                            let v = u32::from_ne_bytes([px[0], px[1], px[2], px[3]]) | opaque;
                            px.copy_from_slice(&v.to_ne_bytes());
                        }
                    }
                    let serial = r.serial.fetch_add(1, Ordering::Relaxed) + 1;
                    *r.frame.lock() = Some(VideoFrame { width: w, height: h, data, serial });
                    frame_cb(MpvEvent::Frame);
                }
                (f.rc_free)(rc_ptr.0);
            })?;
            mpv.threads.lock().extend([t1, t2]);
            Ok(mpv)
        }
    }

    /// Sets the size frames are rendered at (physical pixels).
    pub fn set_render_size(&self, w: u32, h: u32) {
        let mut t = self.render.target.lock();
        let (w, h) = (w.clamp(16, 3840), h.clamp(16, 2160));
        if *t != (w, h) {
            *t = (w, h);
            drop(t);
            self.redraw();
        }
    }

    /// Forces a re-render of the current frame (e.g. after resize while paused).
    pub fn redraw(&self) {
        self.render.force.store(true, Ordering::Relaxed);
        let mut w = self.render.wake.lock();
        *w = true;
        self.render.cv.notify_one();
    }

    /// Frees the frame-sized render buffer of a player that stopped drawing.
    pub fn release_render_buffer(&self) {
        self.render.release.store(true, Ordering::Relaxed);
        let mut w = self.render.wake.lock();
        *w = true;
        self.render.cv.notify_one();
    }

    /// Tells the render thread the player painted, so the next frame may be rendered.
    pub fn frame_painted(&self) {
        if self.render.gate.mark_painted() {
            self.redraw();
        }
    }

    pub fn take_frame(&self) -> Option<VideoFrame> {
        self.render.frame.lock().take()
    }

    pub fn presented_frames(&self) -> u64 {
        self.render.serial.load(Ordering::Relaxed)
    }

    /// Queues a command without waiting for mpv. Ok only means it was queued: mpv answers
    /// later, and a command it refuses comes back as [`MpvEvent::CommandFailed`].
    pub fn command(&self, args: &[&str]) -> Result<()> {
        let (_, f) = lib()?;
        let cs: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap_or_default()).collect();
        let mut ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let id = self.next_reply.fetch_add(1, Ordering::Relaxed);
        self.pending.lock().insert(id, args.iter().map(|a| a.to_string()).collect());
        let rc = unsafe { (f.command_async)(self.h.0, id, ptrs.as_mut_ptr()) };
        if rc < 0 {
            self.pending.lock().remove(&id);
            return Err(anyhow!("mpv command {:?}: {}", args.first(), err_str(rc)));
        }
        Ok(())
    }

    pub fn command_sync(&self, args: &[&str]) -> Result<()> {
        let (_, f) = lib()?;
        let cs: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap_or_default()).collect();
        let mut ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let rc = unsafe { (f.command)(self.h.0, ptrs.as_mut_ptr()) };
        if rc < 0 { Err(anyhow!("mpv command {:?}: {}", args.first(), err_str(rc))) } else { Ok(()) }
    }

    // async like `command` (mpv copies the value before returning): the UI thread never
    // waits on mpv's core lock while it opens, seeks or tears down a stream
    pub fn set(&self, name: &str, value: &str) {
        if let Ok((_, f)) = lib() {
            let n = CString::new(name).unwrap_or_default();
            let v = CString::new(value).unwrap_or_default();
            let mut p: *const c_char = v.as_ptr();
            unsafe {
                (f.set_property_async)(self.h.0, 0, n.as_ptr(), MPV_FORMAT_STRING, &mut p as *mut *const c_char as *mut c_void);
            }
        }
    }

    pub fn set_f64(&self, name: &str, mut value: f64) {
        if let Ok((_, f)) = lib() {
            let n = CString::new(name).unwrap_or_default();
            unsafe {
                (f.set_property_async)(self.h.0, 0, n.as_ptr(), MPV_FORMAT_DOUBLE, &mut value as *mut f64 as *mut c_void);
            }
        }
    }

    pub fn set_flag(&self, name: &str, value: bool) {
        if let Ok((_, f)) = lib() {
            let n = CString::new(name).unwrap_or_default();
            let mut v: c_int = value as c_int;
            unsafe {
                (f.set_property_async)(self.h.0, 0, n.as_ptr(), MPV_FORMAT_FLAG, &mut v as *mut c_int as *mut c_void);
            }
        }
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        let (_, f) = lib().ok()?;
        let n = CString::new(name).ok()?;
        let mut v: f64 = 0.0;
        let rc = unsafe { (f.get_property)(self.h.0, n.as_ptr(), MPV_FORMAT_DOUBLE, &mut v as *mut f64 as *mut c_void) };
        (rc >= 0).then_some(v)
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let (_, f) = lib().ok()?;
        let n = CString::new(name).ok()?;
        let mut p: *mut c_char = std::ptr::null_mut();
        let rc = unsafe { (f.get_property)(self.h.0, n.as_ptr(), MPV_FORMAT_STRING, &mut p as *mut *mut c_char as *mut c_void) };
        if rc < 0 || p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() };
        unsafe { (f.free)(p as *mut c_void) };
        Some(s)
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // 0) stop playback while the render thread still runs: a frame the VO is waiting to
        //    flip gets consumed instead of stalling teardown for vo_libmpv's 200 ms timeout.
        //    `stop` only queues the teardown, so wait (bounded) until the VO is gone.
        if self.command_sync(&["stop"]).is_ok() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline
                && !(self.get_string("idle-active").as_deref() == Some("yes")
                    && self.get_string("vo-configured").as_deref() != Some("yes"))
            {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        self.render.stop.store(true, Ordering::Relaxed);
        {
            let mut w = self.render.wake.lock();
            *w = true;
            self.render.cv.notify_all();
        }
        let threads: Vec<_> = self.threads.lock().drain(..).collect();
        let mut it = threads.into_iter();
        let ev = it.next();
        // 1) join the render thread (it frees the render context)
        for t in it {
            let _ = t.join();
        }
        // 2) ask the core to quit; the event thread exits on SHUTDOWN
        let _ = self.command_sync(&["quit"]);
        if let Some(t) = ev {
            let _ = t.join();
        }
        // 3) destroy once nobody is waiting on the handle
        if let Ok((_, f)) = lib() {
            unsafe {
                (f.terminate_destroy)(self.h.0);
            }
        }
    }
}

fn err_str(rc: c_int) -> String {
    lib()
        .ok()
        .map(|(_, f)| unsafe { CStr::from_ptr((f.error_string)(rc)).to_string_lossy().into_owned() })
        .unwrap_or_else(|| rc.to_string())
}

#[cfg(test)]
mod tests {
    use super::FrameGate;

    #[test]
    fn frame_gate_renders_one_frame_per_paint() {
        let g = FrameGate::new();
        assert!(g.admit(false), "the first frame renders before any paint");
        assert!(!g.admit(false), "no paint since: the next frame is skipped");
        assert!(!g.admit(false));
        assert!(g.mark_painted(), "a paint after a skip asks for a redraw");
        assert!(g.admit(true), "the redraw renders");
    }

    #[test]
    fn frame_gate_paint_without_skip_needs_no_redraw() {
        let g = FrameGate::new();
        assert!(g.admit(false));
        assert!(!g.mark_painted(), "nothing was skipped");
        assert!(g.admit(false), "painted: the next frame renders");
    }

    #[test]
    fn frame_gate_forced_render_ignores_paint_state() {
        let g = FrameGate::new();
        assert!(g.admit(false));
        assert!(g.admit(true), "resize/seek redraws render even without a paint");
        assert!(!g.admit(false), "and still wait for the next paint");
        assert!(g.mark_painted());
    }

    #[test]
    fn frame_gate_hidden_window_skips_until_painted() {
        let g = FrameGate::new();
        assert!(g.admit(false));
        for _ in 0..600 {
            assert!(!g.admit(false), "10 s of 60 fps with the window hidden render nothing");
        }
        assert!(g.mark_painted());
        assert!(!g.mark_painted(), "the redraw request is one-shot");
    }

    #[test]
    fn frame_gate_concurrent_paint_never_loses_a_skip() {
        use std::sync::Arc;
        for _ in 0..2000 {
            let g = Arc::new(FrameGate::new());
            assert!(g.admit(false));
            let g2 = g.clone();
            let ui = std::thread::spawn(move || g2.mark_painted());
            let rendered = g.admit(false);
            let redraw = ui.join().unwrap();
            // either the frame rendered, or the paint saw the skip and asked for a redraw
            assert!(rendered || redraw);
        }
    }

    #[test]
    fn frame_gate_restore_painted_unblocks_after_error() {
        let g = FrameGate::new();
        assert!(g.admit(false));
        assert!(!g.admit(false));
        g.restore_painted();
        assert!(g.admit(false), "failed render must not leave the gate permanently closed");
    }

    #[test]
    fn libmpv_renders_skips_without_stall_and_recovers_after_pause_resize() {
        use super::{Mpv, MpvEvent};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        if !super::available() {
            return;
        }
        let log_path = std::env::temp_dir().join(format!("cachytube-mpv-test-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&log_path);
        let log_str = log_path.to_string_lossy().into_owned();

        let (tx, rx) = mpsc::channel::<MpvEvent>();
        let opts = [
            ("vo", "libmpv"),
            ("ao", "null"),
            ("keep-open", "yes"),
            ("idle", "yes"),
            ("terminal", "no"),
            ("load-scripts", "no"),
            ("sws-allow-zimg", "no"),
            ("sws-fast", "yes"),
            ("sws-scaler", "fast-bilinear"),
            ("log-file", log_str.as_str()),
        ];
        let mpv = Mpv::new(&opts, move |ev| {
            let _ = tx.send(ev);
        })
        .expect("Mpv::new");
        mpv.set_render_size(320, 240);

        // Generate a tiny seekable MP4 when ffmpeg is available; otherwise use lavfi testsrc.
        let clip_path = std::env::temp_dir().join(format!("cachytube-mpv-test-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&clip_path);
        let seekable = std::process::Command::new("ffmpeg")
            .args([
                "-y", "-v", "error",
                "-f", "lavfi", "-i", "testsrc=duration=4:size=320x240:rate=30",
                "-f", "lavfi", "-i", "sine=frequency=440:duration=4",
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                "-c:a", "aac",
            ])
            .arg(&clip_path)
            .status()
            .is_ok_and(|s| s.success());
        let src = if seekable {
            clip_path.to_string_lossy().into_owned()
        } else {
            "av://lavfi:testsrc=duration=4:size=320x240:rate=30".into()
        };

        // 1. Load clip with a tricky title starting with '[' and containing ',' and '"'
        let title = r#"[OFFICIAL], "Test" %100% 🎬"#;
        let load_opts = format!("pause=no,force-media-title=%{}%{title}", title.len());
        mpv.command(&["loadfile", &src, "replace", "-1", &load_opts])
            .expect("queue loadfile");

        let wait_frame = |mpv: &Mpv, want_w: Option<u32>, timeout_ms: u64| {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while Instant::now() < deadline {
                if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
                    if let MpvEvent::CommandFailed { args, error } = &ev {
                        panic!("unexpected CommandFailed for {args:?}: {error}");
                    }
                    if matches!(ev, MpvEvent::Frame) {
                        if let Some(f) = mpv.take_frame() {
                            let non_black = f.data.chunks_exact(4).any(|px| px[0] > 16 || px[1] > 16 || px[2] > 16);
                            let opaque = f.data.chunks_exact(4).all(|px| px[3] == 255);
                            if non_black && opaque && want_w.is_none_or(|w| f.width == w) {
                                return Some(f);
                            }
                            mpv.frame_painted();
                        }
                    }
                }
            }
            None
        };

        let first = wait_frame(&mpv, Some(320), 4000).expect("first non-black BGRA frame");
        assert_eq!(first.height, 240);

        // 2. Simulate minimized/hidden window: do NOT call frame_painted() for 900 ms (~27 frames).
        //    SKIP_RENDERING must consume updates cleanly without vo_libmpv stall warnings.
        std::thread::sleep(Duration::from_millis(900));
        while rx.try_recv().is_ok() {}

        // 3. Simulate restoring window: frame_painted() triggers redraw and yields a fresh frame.
        mpv.frame_painted();
        let resumed = wait_frame(&mpv, Some(320), 2000).expect("frame after restoring from hidden state");
        assert!(resumed.serial > first.serial);

        // 4. Pause, seek (when seekable), and resize while paused: set_render_size must produce a 480x360 frame.
        mpv.set_flag("pause", true);
        std::thread::sleep(Duration::from_millis(100));
        mpv.frame_painted();
        if seekable {
            mpv.command(&["seek", "1.5", "absolute+exact"]).unwrap();
            let _ = wait_frame(&mpv, Some(320), 2000).expect("seeked frame while paused");
            mpv.frame_painted();
        }
        mpv.set_render_size(480, 360);
        let resized = wait_frame(&mpv, Some(480), 2000).expect("resized frame while paused");
        assert_eq!(resized.height, 360);

        // 5. Park buffer release + unpause recovery.
        mpv.release_render_buffer();
        mpv.set_flag("pause", false);
        mpv.frame_painted();
        assert!(wait_frame(&mpv, Some(480), 2000).is_some(), "frames must resume after release_render_buffer");

        // 6. Unquoted '[' in loadfile options is rejected (unlike step 1 with mpv_verbatim),
        //    and async command failures surface as MpvEvent::CommandFailed.
        assert!(
            mpv.command(&["loadfile", &src, "replace", "-1", "force-media-title=[unquoted"]).is_err(),
            "unquoted '[' in loadfile options must fail parsing"
        );
        mpv.command(&["sub-remove"]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_failed = false;
        while Instant::now() < deadline {
            if let Ok(MpvEvent::CommandFailed { args, .. }) = rx.recv_timeout(Duration::from_millis(50)) {
                if args.first().map(String::as_str) == Some("sub-remove") {
                    saw_failed = true;
                    break;
                }
            }
        }
        assert!(saw_failed, "expected MpvEvent::CommandFailed for failing async command");

        drop(mpv);
        let _ = std::fs::remove_file(&clip_path);
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let _ = std::fs::remove_file(&log_path);
        assert!(!log.contains("not being called or stuck"), "vo/libmpv stalled while hidden:\n{log}");
        assert!(!log.contains("Audio/Video desynchronisation"), "A/V desync while hidden:\n{log}");
    }
}
