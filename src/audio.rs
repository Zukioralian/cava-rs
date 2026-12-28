use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

type Handle = *mut c_void;
type Str = *const c_char;
pub type Frame = [i16; 2];
pub const RATE: usize = 48000;
const LIMIT: usize = 8192;

#[derive(Default)]
pub struct Capture {
    pending: Mutex<Vec<Frame>>,
    stop: AtomicBool,
    pw_main: AtomicUsize,
    pw_quit: AtomicUsize,
}

impl Capture {
    pub fn start(method: String, source: String, sample_rate: u32, sample_bits: u32) -> Arc<Self> {
        let capture = Arc::new(Self { pending: Mutex::new(Vec::with_capacity(LIMIT)), ..Self::default() });
        let sink = capture.clone();
        // Only this worker touches native streams. Neither a blocked server nor a
        // paused monitor can hold up the renderer or terminal restoration.
        thread::spawn(move || {
            if method == "fifo" {
                fifo(&source, sample_rate, sample_bits, &sink);
                return;
            }
            let Ok(source) = CString::new(source) else {
                return;
            };
            let pw = (method != "pulse").then(PipeWire::load).flatten();
            let pa = (method != "pipewire").then(Pulse::load).flatten();
            if let Some(api) = &pw {
                api.init();
            }
            while !sink.stopped() {
                if let Some(api) = &pw {
                    api.record(&source, &sink);
                }
                if sink.stopped() {
                    break;
                }
                if let Some(api) = &pa {
                    api.record(&source, &sink);
                }
                thread::sleep(Duration::from_secs(2));
            }
        });
        capture
    }

    fn push(&self, frames: &[Frame]) {
        let frames = &frames[frames.len().saturating_sub(LIMIT)..];
        let mut pending = self.pending.lock().unwrap();
        let discard = (pending.len() + frames.len()).saturating_sub(LIMIT);
        if discard > 0 {
            pending.drain(..discard);
        }
        pending.extend_from_slice(frames);
    }

    pub fn take(&self, out: &mut Vec<Frame>) {
        out.clear();
        std::mem::swap(out, &mut self.pending.lock().unwrap());
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    // Reloading with a new source must not leave the old worker capturing:
    // a stale fifo reader would steal bytes from the new one.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let quit = self.pw_quit.load(Ordering::Relaxed);
        let main = self.pw_main.load(Ordering::Relaxed);
        if quit != 0 && main != 0 {
            let quit: unsafe extern "C" fn(Handle) -> i32 =
                unsafe { std::mem::transmute(quit) };
            unsafe { quit(main as Handle) };
        }
    }

    pub(super) fn register_pw(&self, main: Handle, quit: usize) {
        self.pw_main.store(main as usize, Ordering::Relaxed);
        self.pw_quit.store(quit, Ordering::Relaxed);
        if self.stopped() {
            self.stop();
        }
    }

    pub(super) fn unregister_pw(&self) {
        self.pw_main.store(0, Ordering::Relaxed);
        self.pw_quit.store(0, Ordering::Relaxed);
    }
}

pub fn peak(frames: &[Frame]) -> u16 {
    frames
        .iter()
        .flatten()
        .map(|x| x.unsigned_abs())
        .max()
        .unwrap_or(0)
}

// Each backend is optional at runtime, including on Pulse-only systems.
// Resolve a complete API once and keep the library loaded for the process lifetime.
macro_rules! api {
    ($name:ident, $lib:literal, {$($sym:ident: $ty:ty),+ $(,)?}) => {
        pub(super) struct $name { $($sym: $ty),+ }
        impl $name {
            pub(super) fn load() -> Option<Self> {
                unsafe {
                    let lib = libc::dlopen($lib.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_NOW);
                    if lib.is_null() { return None; }
                    $(let $sym = libc::dlsym(lib, concat!(stringify!($sym), "\0").as_ptr().cast());
                      if $sym.is_null() { libc::dlclose(lib); return None; })+
                    Some(Self { $($sym: std::mem::transmute::<Handle, $ty>($sym)),+ })
                }
            }
        }
    };
}

#[repr(C)]
struct Spec {
    format: i32,
    rate: u32,
    channels: u8,
}
api!(Pulse, c"libpulse-simple.so.0", {
    pa_simple_new: unsafe extern "C" fn(Str, Str, i32, Str, Str, *const Spec, Handle, *const u32, *mut i32) -> Handle,
    pa_simple_read: unsafe extern "C" fn(Handle, Handle, usize, *mut i32) -> i32,
    pa_simple_free: unsafe extern "C" fn(Handle),
});
impl Pulse {
    fn record(&self, source: &CStr, sink: &Capture) {
        let device = match source.to_bytes() {
            b"auto" => c"@DEFAULT_MONITOR@".as_ptr(),
            b"auto_input" => ptr::null(),
            _ => source.as_ptr(),
        };
        let spec = Spec {
            format: if cfg!(target_endian = "little") { 3 } else { 4 },
            rate: RATE as u32,
            channels: 2,
        };
        let mut block = [[0; 2]; 512];
        let bytes = size_of_val(&block);
        // pa_buffer_attr: bound the capture queue and request one block per fragment.
        let attr = [bytes as u32 * 4, u32::MAX, u32::MAX, u32::MAX, bytes as u32];
        unsafe {
            let stream = (self.pa_simple_new)(
                ptr::null(),
                c"omni-cava".as_ptr(),
                2,
                device,
                c"Spectrum".as_ptr(),
                &spec,
                ptr::null_mut(),
                attr.as_ptr(),
                ptr::null_mut(),
            );
            if stream.is_null() {
                return;
            }
            while !sink.stopped()
                && (self.pa_simple_read)(stream, block.as_mut_ptr().cast(), bytes, ptr::null_mut())
                    == 0
            {
                sink.push(&block);
            }
            (self.pa_simple_free)(stream);
        }
    }
}

mod pipewire;
use pipewire::PipeWire;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_reader_gets_latest_audio() {
        let capture = Capture::default();
        capture.push(&[[1, 2]; LIMIT]);
        capture.push(&[[3, i16::MIN]; 4]);
        let mut data = Vec::new();
        capture.take(&mut data);
        assert_eq!(data.len(), LIMIT);
        assert_eq!(data[LIMIT - 1], [3, i16::MIN]);
        assert_eq!(peak(&data), 32768);
        capture.take(&mut data);
        assert_eq!(peak(&data), 0);
    }
    #[test]
    fn resample_phase_is_continuous() {
        // 44100 -> 48000 over many chunks: output count must match the
        // rate ratio, not lose a fraction of a frame per chunk.
        let step = 44100. / RATE as f64;
        let (mut phase, mut prev, mut total) = (0., None, 0usize);
        for chunk in 0..100 {
            let frames: Vec<Frame> = (0..512).map(|i| [(chunk * 512 + i) as i16, 0]).collect();
            total += resample(&frames, &mut phase, &mut prev, step).len();
        }
        let want = (100 * 512) as f64 / step;
        assert!((total as f64 - want).abs() < 2., "total {total} want {want}");
        assert!(phase > -1. && phase < 0.);
    }
    #[test]
    fn stopped_fifo_reader_releases_the_fifo() {
        let path = std::env::temp_dir().join("omni-cava-stop-test.fifo");
        let _ = std::fs::remove_file(&path);
        let c = CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let first = Capture::start("fifo".into(), path.to_str().unwrap().into(), 48000, 16);
        std::thread::sleep(Duration::from_millis(200));
        first.stop();
        std::thread::sleep(Duration::from_millis(200));
        let second = Capture::start("fifo".into(), path.to_str().unwrap().into(), 48000, 16);
        std::thread::sleep(Duration::from_millis(200));
        let mut data = Vec::new();
        for _ in 0..20 {
            {
                use std::io::Write;
                if let Ok(mut w) = std::fs::OpenOptions::new().write(true).open(&path) {
                    let _ = w.write_all(&[0xff; 4096]);
                }
            }
            std::thread::sleep(Duration::from_millis(100));
            second.take(&mut data);
            if !data.is_empty() {
                break;
            }
        }
        second.stop();
        assert!(!data.is_empty(), "new reader got no audio");
        let mut stale = Vec::new();
        first.take(&mut stale);
        assert!(stale.is_empty(), "stopped reader stole {} frames", stale.len());
        std::fs::remove_file(path).unwrap();
    }
}

// Linear resample to the analyzer rate (mpd fifo is 44100). Phase may go
// negative between chunks; the previous chunk's last frame covers that span
// instead of clamping, which used to drop a fraction of a frame per chunk.
fn resample(frames: &[Frame], phase: &mut f64, prev: &mut Option<Frame>, step: f64) -> Vec<Frame> {
    let mut out = Vec::new();
    while *phase < (frames.len() - 1) as f64 {
        let (a, b, t) = if *phase < 0. {
            (prev.unwrap_or(frames[0]), frames[0], (*phase + 1.) as f32)
        } else {
            let i = *phase as usize;
            (frames[i], frames[i + 1], (*phase - i as f64) as f32)
        };
        out.push(std::array::from_fn(|ch| {
            (a[ch] as f32 * (1. - t) + b[ch] as f32 * t) as i16
        }));
        *phase += step;
    }
    *phase -= frames.len() as f64;
    *prev = frames.last().copied();
    out
}

fn fifo(path: &str, rate: u32, bits: u32, sink: &Capture) {
    use std::io::Read;
    let bytes = (bits / 8) as usize;
    let mut buf = vec![0u8; 512 * 2 * bytes];
    let mut carry: Vec<u8> = Vec::new();
    let mut phase = 0f64;
    let mut prev = None;
    let step = rate.max(1) as f64 / RATE as f64;
    while !sink.stopped() {
        // O_RDWR on a fifo never blocks and never reports EOF, so a writer
        // that opens, writes and closes (or restarts, e.g. mpd) cannot race
        // the reopen cycle and lose its bytes to a closed read end.
        let fd = unsafe {
            let c = match CString::new(path) { Ok(c) => c, Err(_) => return };
            let fd = libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK);
            if fd < 0 {
                libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK)
            } else {
                fd
            }
        };
        if fd < 0 {
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        while !sink.stopped() {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    carry.extend_from_slice(&buf[..n]);
                    let frame = 2 * bytes;
                    let whole = carry.len() / frame * frame;
                    let mut frames: Vec<Frame> = Vec::with_capacity(whole / frame);
                    for chunk in carry[..whole].chunks_exact(frame) {
                        let sample = |b: &[u8]| -> i16 {
                            match bits {
                                8 => (b[0] as i8 as i32 * 256) as i16,
                                32 => (i32::from_le_bytes(b[..4].try_into().unwrap()) >> 16) as i16,
                                _ => i16::from_le_bytes([b[0], b[1]]),
                            }
                        };
                        frames.push([sample(&chunk[..bytes]), sample(&chunk[bytes..])]);
                    }
                    carry.drain(..whole);
                    if (step - 1.).abs() < 0.001 {
                        sink.push(&frames);
                    } else if !frames.is_empty() {
                        sink.push(&resample(&frames, &mut phase, &mut prev, step));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}
use std::os::unix::io::FromRawFd;
