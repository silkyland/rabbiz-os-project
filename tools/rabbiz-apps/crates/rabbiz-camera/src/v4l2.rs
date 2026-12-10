//! Pure-Rust zero-copy V4L2 MMAP capture & live AE/AWB worker thread.
//!
//! Uses direct Linux V4L2 ioctls via `libc` so there is zero FFmpeg process
//! overhead and direct access to `V4L2_PIX_FMT_SGBRG10` + `V4L2_CID_EXPOSURE`
//! / `V4L2_CID_ANALOGUE_GAIN` for real-time closed-loop auto-exposure.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::fs;
use std::mem;
use std::os::unix::io::RawFd;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use de_api::Pixels;

use crate::isp::{self, AeState, AwbState, ToneLut};

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_PIX_FMT_SGBRG10: u32 = u32::from_le_bytes(*b"GB10");
const V4L2_CID_EXPOSURE: u32 = 0x0098_0911;
const V4L2_CID_ANALOGUE_GAIN: u32 = 0x009e_0903;

// Linux generic ioctl encoding (_IOR/_IOW/_IOWR)
const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    ((dir as libc::c_ulong) << 30)
        | ((size as libc::c_ulong) << 16)
        | ((ty as libc::c_ulong) << 8)
        | (nr as libc::c_ulong)
}
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const VIDIOC_QUERYCAP: libc::c_ulong = ioc(IOC_READ, b'V', 0, mem::size_of::<V4l2Capability>());
const VIDIOC_S_FMT: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'V', 5, mem::size_of::<V4l2Format>());
const VIDIOC_REQBUFS: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    b'V',
    8,
    mem::size_of::<V4l2RequestBuffers>(),
);
const VIDIOC_QUERYBUF: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'V', 9, mem::size_of::<V4l2Buffer>());
const VIDIOC_QBUF: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    b'V',
    15,
    mem::size_of::<V4l2Buffer>(),
);
const VIDIOC_DQBUF: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    b'V',
    17,
    mem::size_of::<V4l2Buffer>(),
);
const VIDIOC_STREAMON: libc::c_ulong = ioc(IOC_WRITE, b'V', 18, mem::size_of::<u32>());
const VIDIOC_STREAMOFF: libc::c_ulong = ioc(IOC_WRITE, b'V', 19, mem::size_of::<u32>());
const VIDIOC_S_CTRL: libc::c_ulong = ioc(
    IOC_READ | IOC_WRITE,
    b'V',
    28,
    mem::size_of::<V4l2Control>(),
);

#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
struct V4l2Format {
    type_: u32,
    _pad: u32,
    fmt: V4l2FormatUnion,
}

#[repr(C)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    raw: [u8; 200],
}

#[repr(C)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
union V4l2BufferM {
    offset: u32,
    userptr: usize,
    fd: i32,
}

#[repr(C)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
struct V4l2Control {
    id: u32,
    value: i32,
}

#[derive(Debug, Clone)]
pub struct CameraInfo {
    pub path: String,
    pub card: String,
    pub is_front: bool,
}

/// Discover all V4L2 video capture devices (`/dev/video0..7`).
#[must_use]
pub fn discover_cameras() -> Vec<CameraInfo> {
    let mut cams = Vec::new();
    for idx in 0..8 {
        let path = format!("/dev/video{idx}");
        if fs::metadata(&path).is_err() {
            continue;
        }
        let Ok(cpath) = CString::new(path.as_str()) else {
            continue;
        };
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        if fd < 0 {
            continue;
        }
        let mut cap: V4l2Capability = unsafe { mem::zeroed() };
        let ok = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP, &mut cap) } == 0;
        unsafe { libc::close(fd) };
        if ok && (cap.capabilities & V4L2_CAP_VIDEO_CAPTURE) != 0 {
            let card = String::from_utf8_lossy(&cap.card)
                .trim_end_matches('\0')
                .to_string();
            let is_front = card.to_ascii_lowercase().contains("front")
                || card.to_ascii_lowercase().contains("hi1336");
            cams.push(CameraInfo {
                path,
                card,
                is_front,
            });
        }
    }
    cams
}

/// Latest frame + telemetry shared from capture worker to UI thread.
pub struct SharedFrame {
    pub preview: Option<Pixels>,
    pub raw_w: usize,
    pub raw_h: usize,
    pub raw16: Vec<u16>,
    pub awb: AwbState,
    pub fps: f32,
    pub iso: u32,
    pub shutter_denom: u32,
    pub seq: u64,
    pub is_front: bool,
    pub card: String,
    pub ev_comp: f32,
    pub meter_roi: Option<(f32, f32)>,
}

impl Default for SharedFrame {
    fn default() -> Self {
        Self {
            preview: None,
            raw_w: 1024,
            raw_h: 768,
            raw16: Vec::new(),
            awb: AwbState::default(),
            fps: 0.0,
            iso: 200,
            shutter_denom: 30,
            seq: 0,
            is_front: true,
            card: "Demo".into(),
            ev_comp: 0.0,
            meter_roi: None,
        }
    }
}

pub struct CameraWorker {
    stop: Arc<AtomicBool>,
    pub shared: Arc<Mutex<SharedFrame>>,
    handle: Option<JoinHandle<()>>,
}

impl CameraWorker {
    pub fn start(cam: Option<CameraInfo>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(SharedFrame::default()));
        let stop_t = Arc::clone(&stop);
        let shared_t = Arc::clone(&shared);

        let handle = thread::spawn(move || {
            if let Some(info) = cam {
                if let Err(err) = run_v4l2_loop(&info, &stop_t, &shared_t) {
                    eprintln!("rabbiz-camera: V4L2 error on {}: {err}", info.path);
                    run_demo_loop(&stop_t, &shared_t);
                }
            } else {
                run_demo_loop(&stop_t, &shared_t);
            }
        });

        Self {
            stop,
            shared,
            handle: Some(handle),
        }
    }

    pub fn set_ev(&self, ev: f32) {
        if let Ok(mut s) = self.shared.lock() {
            s.ev_comp = ev.clamp(-2.0, 2.0);
        }
    }

    pub fn set_meter_roi(&self, roi: Option<(f32, f32)>) {
        if let Ok(mut s) = self.shared.lock() {
            s.meter_roi = roi;
        }
    }

    /// Capture a high-quality full-resolution portrait still from the latest raw frame.
    #[must_use]
    pub fn capture_hq_still(&self, lut: &ToneLut) -> Option<Pixels> {
        let s = self.shared.lock().ok()?;
        if !s.raw16.is_empty() && s.raw16.len() >= s.raw_w * s.raw_h {
            Some(isp::demosaic_still_hq_portrait(
                &s.raw16,
                s.raw_w,
                s.raw_h,
                s.is_front,
                lut,
                &s.awb,
            ))
        } else {
            s.preview.clone()
        }
    }
}

impl Drop for CameraWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn set_ctrl(fd: RawFd, id: u32, value: i32) {
    let mut ctrl = V4l2Control { id, value };
    let _ = unsafe { libc::ioctl(fd, VIDIOC_S_CTRL, &mut ctrl) };
}

fn run_v4l2_loop(
    info: &CameraInfo,
    stop: &AtomicBool,
    shared: &Mutex<SharedFrame>,
) -> Result<(), String> {
    let cpath = CString::new(info.path.as_str()).map_err(|e| e.to_string())?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
    if fd < 0 {
        return Err(format!("open failed: {}", std::io::Error::last_os_error()));
    }

    let mut fmt: V4l2Format = unsafe { mem::zeroed() };
    fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    fmt.fmt.pix = V4l2PixFormat {
        width: 1024,
        height: 768,
        pixelformat: V4L2_PIX_FMT_SGBRG10,
        field: 1,
        bytesperline: 2048,
        sizeimage: 1024 * 768 * 2,
        colorspace: 0,
        priv_: 0,
        flags: 0,
        ycbcr_enc: 0,
        quantization: 0,
        xfer_func: 0,
    };
    if unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut fmt) } < 0 {
        unsafe { libc::close(fd) };
        return Err("VIDIOC_S_FMT failed".into());
    }
    let raw_w = unsafe { fmt.fmt.pix.width } as usize;
    let raw_h = unsafe { fmt.fmt.pix.height } as usize;

    let mut req: V4l2RequestBuffers = unsafe { mem::zeroed() };
    req.count = 4;
    req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    req.memory = V4L2_MEMORY_MMAP;
    if unsafe { libc::ioctl(fd, VIDIOC_REQBUFS, &mut req) } < 0 || req.count < 2 {
        unsafe { libc::close(fd) };
        return Err("VIDIOC_REQBUFS failed".into());
    }

    let mut maps: Vec<(*mut libc::c_void, usize)> = Vec::new();
    for i in 0..req.count {
        let mut buf: V4l2Buffer = unsafe { mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.index = i;
        if unsafe { libc::ioctl(fd, VIDIOC_QUERYBUF, &mut buf) } < 0 {
            cleanup_v4l2(fd, &maps, false);
            return Err("VIDIOC_QUERYBUF failed".into());
        }
        let len = buf.length as usize;
        let off = unsafe { buf.m.offset } as libc::off_t;
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                off,
            )
        };
        if ptr == libc::MAP_FAILED {
            cleanup_v4l2(fd, &maps, false);
            return Err("mmap failed".into());
        }
        maps.push((ptr, len));
        if unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) } < 0 {
            cleanup_v4l2(fd, &maps, false);
            return Err("initial VIDIOC_QBUF failed".into());
        }
    }

    let mut btype = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    if unsafe { libc::ioctl(fd, VIDIOC_STREAMON, &mut btype) } < 0 {
        cleanup_v4l2(fd, &maps, false);
        return Err("VIDIOC_STREAMON failed".into());
    }

    let lut = ToneLut::new();
    let mut awb = AwbState::default();
    let mut ae = AeState::default();
    let mut fps_t0 = Instant::now();
    let mut fps_cnt: u32 = 0;
    let mut fps_val: f32 = 30.0;
    let mut seq: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let pr = unsafe { libc::poll(&mut pfd, 1, 100) };
        if pr <= 0 {
            continue;
        }

        let mut buf: V4l2Buffer = unsafe { mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(fd, VIDIOC_DQBUF, &mut buf) } < 0 {
            continue;
        }

        let idx = buf.index as usize;
        if idx < maps.len() {
            let (ev_comp, meter_roi) = shared
                .lock()
                .map(|s| (s.ev_comp, s.meter_roi))
                .unwrap_or((0.0, None));
            ae.ev_comp = ev_comp;
            ae.meter_roi = meter_roi;

            let (ptr, len) = maps[idx];
            let n_u16 = (len / 2).min(raw_w * raw_h);
            let raw_slice = unsafe { std::slice::from_raw_parts(ptr as *const u16, n_u16) };

            let (preview, mean_luma) = isp::demosaic_preview_portrait(
                raw_slice,
                raw_w,
                raw_h,
                info.is_front,
                &lut,
                &mut awb,
                meter_roi,
            );

            if let Some((new_exp, new_gain)) = ae.step(mean_luma) {
                set_ctrl(fd, V4L2_CID_EXPOSURE, new_exp);
                set_ctrl(fd, V4L2_CID_ANALOGUE_GAIN, new_gain);
            }

            fps_cnt += 1;
            let dt = fps_t0.elapsed();
            if dt >= Duration::from_millis(500) {
                fps_val = fps_cnt as f32 / dt.as_secs_f32();
                fps_cnt = 0;
                fps_t0 = Instant::now();
            }
            seq += 1;

            if let Ok(mut s) = shared.lock() {
                s.preview = Some(preview);
                s.raw_w = raw_w;
                s.raw_h = raw_h;
                if s.raw16.len() != n_u16 {
                    s.raw16.resize(n_u16, 0);
                }
                s.raw16.copy_from_slice(raw_slice);
                s.awb = awb;
                s.fps = fps_val;
                s.iso = ae.iso();
                s.shutter_denom = ae.shutter_denom();
                s.seq = seq;
                s.is_front = info.is_front;
                s.card = info.card.clone();
            }
        }

        let _ = unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) };
    }

    cleanup_v4l2(fd, &maps, true);
    Ok(())
}

fn cleanup_v4l2(fd: RawFd, maps: &[(*mut libc::c_void, usize)], streaming: bool) {
    if streaming {
        let mut btype = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        let _ = unsafe { libc::ioctl(fd, VIDIOC_STREAMOFF, &mut btype) };
    }
    for &(ptr, len) in maps {
        unsafe { libc::munmap(ptr, len) };
    }
    unsafe { libc::close(fd) };
}

fn run_demo_loop(stop: &AtomicBool, shared: &Mutex<SharedFrame>) {
    let mut tick: u32 = 0;
    while !stop.load(Ordering::Relaxed) {
        let preview = isp::demo_preview_portrait(tick);
        tick = tick.wrapping_add(1);
        if let Ok(mut s) = shared.lock() {
            s.preview = Some(preview);
            s.fps = 30.0;
            s.seq = tick as u64;
            s.card = "Demo Pattern".into();
        }
        thread::sleep(Duration::from_millis(33));
    }
}
