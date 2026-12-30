use std::{
    ffi::{CStr, CString, OsString, c_char, c_void},
    io::{self, Read, Seek, SeekFrom},
    ops::RangeInclusive,
    os::unix::{ffi::OsStrExt, fs::FileTypeExt},
    path::Path,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Handle = *mut c_void;
type Str = *const c_char;
pub type Frame = [i16; 2];
pub const RATE: usize = 48000;
const LIMIT: usize = 8192;
// Rates outside this are rejected in the config and in WAV headers: a
// rate of 1 would make the resampler emit 48000 frames per input frame.
pub const SAMPLE_RATES: RangeInclusive<u32> = 8000..=384000;

// A backend attempt reports whether it ever connected, so `auto` can
// tell "nothing works here" (fatal) from "the server went away after
// working" (retry), and an explicit method can fail with the reason.
type BackendResult = Result<bool, (bool, String)>;

#[derive(Default)]
pub struct Capture {
    pending: Mutex<Vec<Frame>>,
    stop: AtomicBool,
    done: AtomicBool,
    // Fatal source error, read by the renderer after it restores the
    // terminal. Set together with `done`.
    error: Mutex<Option<String>>,
    pw_main: AtomicUsize,
    pw_quit: AtomicUsize,
    pw_ready: AtomicBool,
    pw_timed_out: AtomicBool,
}

impl Capture {
    pub fn start(
        method: String,
        source: OsString,
        sample_rate: u32,
        sample_bits: u32,
    ) -> Arc<Self> {
        let capture = Arc::new(Self {
            pending: Mutex::new(Vec::with_capacity(LIMIT)),
            ..Self::default()
        });
        let sink = capture.clone();
        // Preflight what can be checked synchronously (file open and
        // WAV header, fifo existence, backend libraries) so a fatal
        // source error is known before the terminal is taken over.
        match method.as_str() {
            "fifo" => {
                let path = Path::new(&source);
                match std::fs::metadata(path) {
                    Ok(meta) if !meta.file_type().is_fifo() && !meta.is_file() => {
                        capture.fail(format!("fifo source {} is not a fifo", path.display()));
                        return capture;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        capture.fail(if e.kind() == io::ErrorKind::NotFound {
                            format!("fifo source {} does not exist", path.display())
                        } else {
                            format!("cannot open fifo source {}: {e}", path.display())
                        });
                        return capture;
                    }
                }
                thread::spawn(move || {
                    fifo(Path::new(&source), sample_rate, sample_bits, &sink)
                });
                return capture;
            }
            "file" => {
                let path = std::path::PathBuf::from(&source);
                match open_audio_file(&path, sample_rate, sample_bits) {
                    Ok((input, info)) => {
                        thread::spawn(move || file_stream(&path, input, info, &sink));
                    }
                    Err(message) => capture.fail(message),
                }
                return capture;
            }
            "stdin" => {
                thread::spawn(move || stdin(sample_rate, sample_bits, &sink));
                return capture;
            }
            _ => {}
        }
        let explicit = method != "auto";
        let source = match CString::new(source.as_bytes()) {
            Ok(source) => source,
            Err(_) => {
                capture.fail("invalid source name".into());
                return capture;
            }
        };
        let pw = (method == "auto" || method == "pipewire")
            .then(PipeWire::load)
            .flatten();
        let pa = (method == "auto" || method == "pulse")
            .then(Pulse::load)
            .flatten();
        let alsa = (method == "auto" || method == "alsa")
            .then(Alsa::load)
            .flatten();
        if explicit {
            let (available, library) = match method.as_str() {
                "pipewire" => (pw.is_some(), "libpipewire-0.3.so.0"),
                "pulse" => (pa.is_some(), "libpulse-simple.so.0"),
                _ => (alsa.is_some(), "libasound.so.2"),
            };
            if !available {
                capture.fail(format!(
                    "{method} backend unavailable: {library} not found"
                ));
                return capture;
            }
        } else if pw.is_none() && pa.is_none() && alsa.is_none() {
            capture.fail(
                "no audio backend available: libpipewire, libpulse and libasound not found"
                    .into(),
            );
            return capture;
        }
        // Only this worker touches native streams. Neither a blocked server nor a
        // paused monitor can hold up the renderer or terminal restoration.
        thread::spawn(move || {
            if let Some(api) = &pw {
                api.init();
            }
            if method == "pipewire" {
                // An explicit PipeWire source that never links (unknown
                // node, no daemon) would otherwise sit in the main loop
                // forever. A linked but idle monitor reports "paused",
                // which counts as ready, so only a stream stuck before
                // that is declared unavailable.
                let watchdog = sink.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(3));
                    if !watchdog.stopped()
                        && !watchdog.done()
                        && !watchdog.pw_ready.load(Ordering::Relaxed)
                    {
                        watchdog.pw_timed_out.store(true, Ordering::Relaxed);
                        watchdog.quit_pw();
                    }
                });
            }
            let mut ever_connected = false;
            while !sink.stopped() {
                let mut connected = false;
                let mut errors = Vec::new();
                macro_rules! attempt {
                    ($api:expr, $name:literal) => {
                        if let Some(api) = &$api {
                            match api.record(&source, &sink) {
                                Ok(c) => connected |= c,
                                Err((c, e)) => {
                                    connected |= c;
                                    errors.push(format!("{}: {e}", $name));
                                }
                            }
                            if sink.stopped() {
                                return;
                            }
                            if explicit && !errors.is_empty() {
                                sink.fail(errors.pop().unwrap());
                                return;
                            }
                        }
                    };
                }
                attempt!(pw, "pipewire");
                attempt!(pa, "pulse");
                attempt!(alsa, "alsa");
                ever_connected |= connected;
                if !ever_connected {
                    sink.fail(format!(
                        "no audio backend could capture from '{}': {}",
                        source.to_string_lossy(),
                        errors.join("; ")
                    ));
                    return;
                }
                // A backend that worked once may come back (server
                // restart, device replugged); keep retrying in auto mode.
                for _ in 0..40 {
                    if sink.stopped() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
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

    // File and stdin inputs end; the renderer quits once the last
    // samples are drained instead of idling on a dead stream.
    pub fn done(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    fn fail(&self, message: String) {
        let mut error = self.error.lock().unwrap();
        if error.is_none() {
            *error = Some(message);
        }
        drop(error);
        self.done.store(true, Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    // Reloading with a new source must not leave the old worker capturing:
    // a stale fifo reader would steal bytes from the new one.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.quit_pw();
    }

    fn quit_pw(&self) {
        let quit = self.pw_quit.load(Ordering::Relaxed);
        let main = self.pw_main.load(Ordering::Relaxed);
        if quit != 0 && main != 0 {
            let quit: unsafe extern "C" fn(Handle) -> i32 = unsafe { std::mem::transmute(quit) };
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

    pub(super) fn set_pw_ready(&self) {
        self.pw_ready.store(true, Ordering::Relaxed);
    }

    pub(super) fn reset_pw(&self) {
        self.pw_ready.store(false, Ordering::Relaxed);
        self.pw_timed_out.store(false, Ordering::Relaxed);
    }

    pub(super) fn pw_timed_out(&self) -> bool {
        self.pw_timed_out.load(Ordering::Relaxed)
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
    pa_strerror: unsafe extern "C" fn(i32) -> Str,
});
impl Pulse {
    fn record(&self, source: &CStr, sink: &Capture) -> BackendResult {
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
            let mut error = 0;
            let stream = (self.pa_simple_new)(
                ptr::null(),
                c"omni-cava".as_ptr(),
                2,
                device,
                c"Spectrum".as_ptr(),
                &spec,
                ptr::null_mut(),
                attr.as_ptr(),
                &mut error,
            );
            if stream.is_null() {
                return Err((
                    false,
                    format!(
                        "cannot capture from '{}': {}",
                        source.to_string_lossy(),
                        CStr::from_ptr((self.pa_strerror)(error)).to_string_lossy()
                    ),
                ));
            }
            let mut result = Ok(true);
            while !sink.stopped() {
                let mut error = 0;
                if (self.pa_simple_read)(stream, block.as_mut_ptr().cast(), bytes, &mut error)
                    != 0
                {
                    if !sink.stopped() {
                        result = Err((
                            true,
                            format!(
                                "capture from '{}' failed: {}",
                                source.to_string_lossy(),
                                CStr::from_ptr((self.pa_strerror)(error)).to_string_lossy()
                            ),
                        ));
                    }
                    break;
                }
                sink.push(&block);
            }
            (self.pa_simple_free)(stream);
            result
        }
    }
}

// ALSA capture through libasound, dlopen like the other backends, so the
// binary keeps its single libc dependency. The default device follows
// ~/.asoundrc; capturing what plays needs a loopback device there.
api!(Alsa, c"libasound.so.2", {
    snd_pcm_open: unsafe extern "C" fn(*mut Handle, Str, i32, i32) -> i32,
    snd_pcm_set_params: unsafe extern "C" fn(Handle, i32, i32, u32, u32, i32, u32) -> i32,
    snd_pcm_readi: unsafe extern "C" fn(Handle, Handle, usize) -> isize,
    snd_pcm_recover: unsafe extern "C" fn(Handle, i32, i32) -> i32,
    snd_pcm_close: unsafe extern "C" fn(Handle) -> i32,
    snd_strerror: unsafe extern "C" fn(i32) -> Str,
    snd_lib_error_set_handler: unsafe extern "C" fn(
        Option<unsafe extern "C" fn(Str, i32, Str, i32, Str, ...)>,
    ) -> i32,
});

// libasound prints its own diagnostics to stderr, which would scribble
// over the terminal UI; the errors are reported through Capture instead.
unsafe extern "C" fn silent_alsa_error(_: Str, _: i32, _: Str, _: i32, _: Str, _: ...) {}

impl Alsa {
    fn record(&self, source: &CStr, sink: &Capture) -> BackendResult {
        let device = match source.to_bytes() {
            b"auto" | b"auto_input" => c"default".as_ptr(),
            _ => source.as_ptr(),
        };
        let mut pcm: Handle = ptr::null_mut();
        unsafe {
            (self.snd_lib_error_set_handler)(Some(silent_alsa_error));
            // SND_PCM_STREAM_CAPTURE, blocking mode.
            let opened = (self.snd_pcm_open)(&mut pcm, device, 1, 0);
            if opened < 0 {
                return Err((
                    false,
                    format!(
                        "cannot open capture device '{}': {}",
                        source.to_string_lossy(),
                        CStr::from_ptr((self.snd_strerror)(opened)).to_string_lossy()
                    ),
                ));
            }
            // S16_LE, RW_INTERLEAVED, stereo at the analyzer rate.
            let format = if cfg!(target_endian = "little") { 2 } else { 3 };
            let configured =
                (self.snd_pcm_set_params)(pcm, format, 3, 2, RATE as u32, 1, 50_000);
            if configured < 0 {
                let message = format!(
                    "cannot configure capture device '{}': {}",
                    source.to_string_lossy(),
                    CStr::from_ptr((self.snd_strerror)(configured)).to_string_lossy()
                );
                (self.snd_pcm_close)(pcm);
                return Err((false, message));
            }
            let mut block = [[0; 2]; 512];
            let mut result = Ok(true);
            while !sink.stopped() {
                let got = (self.snd_pcm_readi)(pcm, block.as_mut_ptr().cast(), block.len());
                if got > 0 {
                    sink.push(&block[..got as usize]);
                } else if got < 0 && (self.snd_pcm_recover)(pcm, got as i32, 1) < 0 {
                    if !sink.stopped() {
                        result = Err((
                            true,
                            format!(
                                "capture from '{}' failed: {}",
                                source.to_string_lossy(),
                                CStr::from_ptr((self.snd_strerror)(got as i32)).to_string_lossy()
                            ),
                        ));
                    }
                    break;
                }
            }
            (self.snd_pcm_close)(pcm);
            result
        }
    }
}

mod pipewire;
use pipewire::PipeWire;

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

fn push_resampled(
    frames: &[Frame],
    rate: u32,
    phase: &mut f64,
    prev: &mut Option<Frame>,
    sink: &Capture,
) {
    if frames.is_empty() {
        return;
    }
    let step = rate.max(1) as f64 / RATE as f64;
    if (step - 1.).abs() < 0.001 {
        sink.push(frames);
    } else {
        sink.push(&resample(frames, phase, prev, step));
    }
}

// Pace a faster-than-real-time source (file, stdin pipe) against the
// wall clock. Without this a quick pipe fills the bounded pending
// buffer and the oldest samples are dropped before the renderer sees
// them. Sleeping here back-pressures the writer instead.
struct Pacer {
    // The clock starts at the first chunk, not at thread spawn: a
    // writer that takes a while to produce its first bytes must not
    // make the pacer burst to catch up with time before any audio.
    start: Option<Instant>,
    played: u64,
    rate: u32,
}

impl Pacer {
    fn new(rate: u32) -> Self {
        Self {
            start: None,
            played: 0,
            rate: rate.max(1),
        }
    }

    fn advance(&mut self, frames: usize, sink: &Capture) {
        let start = *self.start.get_or_insert_with(Instant::now);
        self.played += frames as u64;
        let due = Duration::from_secs_f64(self.played as f64 / self.rate as f64);
        loop {
            let elapsed = start.elapsed();
            if elapsed >= due {
                // Fell behind (writer jitter, suspend, stalled
                // renderer): restart the clock instead of bursting
                // into the bounded pending buffer and dropping audio.
                if elapsed > due + Duration::from_millis(100) {
                    self.start = Some(Instant::now());
                    self.played = 0;
                }
                return;
            }
            if sink.stopped() {
                return;
            }
            thread::sleep((due - elapsed).min(Duration::from_millis(50)));
        }
    }
}

fn fifo(path: &Path, rate: u32, bits: u32, sink: &Capture) {
    use std::os::unix::io::FromRawFd;
    let bytes = (bits / 8) as usize;
    let mut buf = vec![0u8; 512 * 2 * bytes];
    let mut carry: Vec<u8> = Vec::new();
    let mut phase = 0f64;
    let mut prev = None;
    let step = rate.max(1) as f64 / RATE as f64;
    let mut opened_once = false;
    while !sink.stopped() {
        // O_RDWR on a fifo never blocks and never reports EOF, so a writer
        // that opens, writes and closes (or restarts, e.g. mpd) cannot race
        // the reopen cycle and lose its bytes to a closed read end.
        let fd = unsafe {
            let c = match CString::new(path.as_os_str().as_bytes()) {
                Ok(c) => c,
                Err(_) => {
                    sink.fail(format!("invalid fifo path {}", path.display()));
                    return;
                }
            };
            let fd = libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK);
            if fd < 0 {
                libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK)
            } else {
                fd
            }
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if !opened_once {
                // An explicit fifo that is not there is a configuration
                // error, not something to wait for in silence. Once it
                // has opened, a writer restart may briefly remove it,
                // so later failures keep retrying.
                sink.fail(if error.kind() == io::ErrorKind::NotFound {
                    format!("fifo source {} does not exist", path.display())
                } else {
                    format!("cannot open fifo source {}: {error}", path.display())
                });
                return;
            }
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        opened_once = true;
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        while !sink.stopped() {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    carry.extend_from_slice(&buf[..n]);
                    let frame = 2 * bytes;
                    let whole = carry.len() / frame * frame;
                    let frames = decode_fifo(&carry[..whole], bits);
                    carry.drain(..whole);
                    if (step - 1.).abs() < 0.001 {
                        sink.push(&frames);
                    } else if !frames.is_empty() {
                        sink.push(&resample(&frames, &mut phase, &mut prev, step));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

// mpd-style fifo PCM: 8-bit samples are signed there, unlike WAV.
fn decode_fifo(bytes: &[u8], bits: u32) -> Vec<Frame> {
    if bits == 8 {
        return bytes
            .chunks_exact(2)
            .map(|chunk| {
                [
                    (chunk[0] as i8 as i32 * 256) as i16,
                    (chunk[1] as i8 as i32 * 256) as i16,
                ]
            })
            .collect();
    }
    decode(bytes, bits, 2)
}

// Decode interleaved PCM into stereo frames. Mono is duplicated and
// extra channels are skipped.
fn decode(bytes: &[u8], bits: u32, channels: usize) -> Vec<Frame> {
    let width = (bits / 8).max(1) as usize;
    let frame = width * channels.max(1);
    let sample = |b: &[u8]| -> i16 {
        match bits {
            8 => ((b[0] as i32 - 128) * 256) as i16,
            24 => {
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                (v >> 8) as i16
            }
            32 => (i32::from_le_bytes(b[..4].try_into().unwrap()) >> 16) as i16,
            _ => i16::from_le_bytes([b[0], b[1]]),
        }
    };
    bytes
        .chunks_exact(frame)
        .map(|chunk| {
            let left = sample(&chunk[..width]);
            let right = if channels > 1 {
                sample(&chunk[width..2 * width])
            } else {
                left
            };
            [left, right]
        })
        .collect()
}

// IEEE float samples (WAV format 3), nominally in -1..1.
fn decode_float(bytes: &[u8], bits: u32, channels: usize) -> Vec<Frame> {
    let width = (bits / 8).max(1) as usize;
    let frame = width * channels.max(1);
    let sample = |b: &[u8]| -> i16 {
        let value = if bits == 64 {
            f64::from_le_bytes(b[..8].try_into().unwrap()) as f32
        } else {
            f32::from_le_bytes(b[..4].try_into().unwrap())
        };
        if value.is_finite() {
            (value.clamp(-1., 1.) * 32767.) as i16
        } else {
            0
        }
    };
    bytes
        .chunks_exact(frame)
        .map(|chunk| {
            let left = sample(&chunk[..width]);
            let right = if channels > 1 {
                sample(&chunk[width..2 * width])
            } else {
                left
            };
            [left, right]
        })
        .collect()
}

struct WavInfo {
    float: bool,
    bits: u32,
    channels: usize,
    rate: u32,
    offset: u64,
    length: u64,
}

fn parse_fmt(body: &[u8], size: u32) -> Result<(bool, u32, usize, u32), String> {
    if size < 16 || body.len() < 16 {
        return Err("invalid WAV file: truncated fmt chunk".into());
    }
    let tag = u16::from_le_bytes(body[0..2].try_into().unwrap());
    let channels = u16::from_le_bytes(body[2..4].try_into().unwrap()) as usize;
    let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
    let bits = u16::from_le_bytes(body[14..16].try_into().unwrap()) as u32;
    if channels == 0 || channels > 32 {
        return Err(format!("unsupported WAV channel count {channels}"));
    }
    if !SAMPLE_RATES.contains(&rate) {
        return Err(format!(
            "unsupported WAV sample rate {rate}: expected {}..={}",
            SAMPLE_RATES.start(),
            SAMPLE_RATES.end()
        ));
    }
    // WAVE_FORMAT_EXTENSIBLE wraps the real format in a SubFormat GUID.
    let tag = if tag == 0xfffe {
        // {tag-0000-0010-8000-00aa00389b71} after the two tag bytes.
        const GUID_TAIL: [u8; 14] = [
            0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ];
        if size < 40 || body.len() < 40 {
            return Err("invalid WAV file: truncated extensible fmt chunk".into());
        }
        if body[26..40] != GUID_TAIL[..14] {
            return Err("unsupported WAV extensible SubFormat GUID".into());
        }
        u16::from_le_bytes(body[24..26].try_into().unwrap())
    } else {
        tag
    };
    match tag {
        1 if matches!(bits, 8 | 16 | 24 | 32) => Ok((false, bits, channels, rate)),
        1 => Err(format!(
            "unsupported WAV PCM bit depth {bits}: use 8, 16, 24 or 32"
        )),
        3 if matches!(bits, 32 | 64) => Ok((true, bits, channels, rate)),
        3 => Err(format!(
            "unsupported WAV float bit depth {bits}: use 32 or 64"
        )),
        6 => Err("unsupported WAV audio format 6 (A-law): convert to PCM or float".into()),
        7 => Err("unsupported WAV audio format 7 (mu-law): convert to PCM or float".into()),
        _ => Err(format!(
            "unsupported WAV audio format {tag}: convert to PCM or float"
        )),
    }
}

// Scan every chunk, in whatever order they appear: data may precede
// fmt. Anything RIFF-shaped but broken is an error, never raw noise.
fn parse_wav<R: Read + Seek>(reader: &mut R, file_len: u64) -> Result<WavInfo, String> {
    let mut header = [0u8; 12];
    reader
        .seek(SeekFrom::Start(0))
        .and_then(|_| reader.read_exact(&mut header))
        .map_err(|_| "invalid WAV file: truncated RIFF header".to_string())?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err("invalid WAV file: missing RIFF/WAVE header".into());
    }
    let mut fmt = None;
    let mut data = None;
    let mut pos = 12u64;
    while pos + 8 <= file_len {
        let mut chunk = [0u8; 8];
        reader
            .seek(SeekFrom::Start(pos))
            .and_then(|_| reader.read_exact(&mut chunk))
            .map_err(|e| format!("cannot read WAV file: {e}"))?;
        let size = u32::from_le_bytes(chunk[4..8].try_into().unwrap()) as u64;
        let body = pos + 8;
        let available = file_len.saturating_sub(body);
        match &chunk[0..4] {
            b"fmt " => {
                if size > available {
                    return Err("invalid WAV file: truncated fmt chunk".into());
                }
                let mut bytes = vec![0u8; (size.min(64)) as usize];
                reader
                    .seek(SeekFrom::Start(body))
                    .and_then(|_| reader.read_exact(&mut bytes))
                    .map_err(|e| format!("cannot read WAV file: {e}"))?;
                fmt = Some(parse_fmt(&bytes, size as u32)?);
            }
            b"data" => {
                // Streaming writers leave 0xffffffff here; clamp to EOF.
                data = Some((body, size.min(available)));
            }
            _ => {
                if size > available && (fmt.is_none() || data.is_none()) {
                    return Err(format!(
                        "invalid WAV file: truncated {} chunk",
                        String::from_utf8_lossy(&chunk[0..4])
                    ));
                }
            }
        }
        if fmt.is_some() && data.is_some() {
            break;
        }
        let next = body + size + (size & 1);
        if next <= pos {
            return Err("invalid WAV file: broken chunk layout".into());
        }
        pos = next;
    }
    let (float, bits, channels, rate) =
        fmt.ok_or_else(|| "invalid WAV file: missing fmt chunk".to_string())?;
    let (offset, length) =
        data.ok_or_else(|| "invalid WAV file: missing data chunk".to_string())?;
    Ok(WavInfo {
        float,
        bits,
        channels,
        rate,
        offset,
        length,
    })
}

// WAV (PCM 8/16/24/32-bit or float, any channel count, first two used)
// or raw interleaved PCM, looped at real-time speed. The file is
// streamed in chunks and rewound with a seek, never loaded whole.
// The rate and format come from the WAV header when there is one,
// else from the config.
fn open_audio_file(
    path: &Path,
    rate: u32,
    bits: u32,
) -> Result<(std::fs::File, WavInfo), String> {
    // Stat before opening: opening a fifo would block until a writer
    // appears, before the type check below could reject it.
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot open audio file {}: {e}", path.display()))?;
    if meta.is_dir() {
        return Err(format!("audio file {} is a directory", path.display()));
    }
    if meta.file_type().is_fifo() {
        return Err(format!(
            "{} is a fifo: use the fifo input method for it",
            path.display()
        ));
    }
    let file_len = meta.len();
    let mut input = std::fs::File::open(path)
        .map_err(|e| format!("cannot open audio file {}: {e}", path.display()))?;
    if file_len == 0 {
        return Err(format!("audio file {} is empty", path.display()));
    }
    let mut probe = [0u8; 12];
    let probed = input.read(&mut probe).unwrap_or(0);
    let info = if probed >= 4 && &probe[0..4] == b"RIFF" {
        parse_wav(&mut input, file_len).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        WavInfo {
            float: false,
            bits,
            channels: 2,
            rate,
            offset: 0,
            length: file_len,
        }
    };
    if !SAMPLE_RATES.contains(&info.rate) || !matches!(info.bits, 8 | 16 | 24 | 32 | 64) {
        return Err(format!(
            "{}: unsupported sample rate {} or bit depth {}",
            path.display(),
            info.rate,
            info.bits
        ));
    }
    let frame_bytes = (info.bits / 8) as usize * info.channels;
    if info.length < frame_bytes as u64 {
        return Err(format!(
            "audio file {} has no complete audio frames",
            path.display()
        ));
    }
    Ok((input, info))
}

fn file_stream(path: &Path, mut input: std::fs::File, info: WavInfo, sink: &Capture) {
    let frame_bytes = (info.bits / 8) as usize * info.channels;
    let (mut phase, mut prev) = (0f64, None);
    let mut pacer = Pacer::new(info.rate);
    let mut carry: Vec<u8> = Vec::new();
    let chunk_frames = (info.rate / 60).clamp(64, 1024) as usize;
    let mut buf = vec![0u8; frame_bytes * chunk_frames];
    let mut remaining = 0u64;
    while !sink.stopped() {
        if remaining == 0 {
            if let Err(e) = input.seek(SeekFrom::Start(info.offset)) {
                sink.fail(format!("cannot seek in audio file {}: {e}", path.display()));
                return;
            }
            remaining = info.length;
            carry.clear();
        }
        let want = remaining.min(buf.len() as u64) as usize;
        match input.read(&mut buf[..want]) {
            Ok(0) => {
                sink.fail(format!(
                    "audio file {} ended unexpectedly",
                    path.display()
                ));
                return;
            }
            Ok(n) => {
                remaining -= n as u64;
                carry.extend_from_slice(&buf[..n]);
                let whole = carry.len() / frame_bytes * frame_bytes;
                let frames = if info.float {
                    decode_float(&carry[..whole], info.bits, info.channels)
                } else {
                    decode(&carry[..whole], info.bits, info.channels)
                };
                carry.drain(..whole);
                let count = frames.len();
                push_resampled(&frames, info.rate, &mut phase, &mut prev, sink);
                pacer.advance(count, sink);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                sink.fail(format!("cannot read audio file {}: {e}", path.display()));
                return;
            }
        }
    }
}

// Raw interleaved PCM on stdin, for pipes from ffmpeg, sox and friends.
// The terminal keys are unavailable in this mode; Ctrl+C still quits.
// A pipe that delivers faster than real time is paced, not dropped.
fn stdin(rate: u32, bits: u32, sink: &Capture) {
    stdin_from(io::stdin().lock(), rate, bits, sink);
}

fn stdin_from<R: Read>(mut input: R, rate: u32, bits: u32, sink: &Capture) {
    let width = (bits / 8).max(1) as usize;
    let chunk_frames = (rate / 60).clamp(64, 512) as usize;
    let mut buf = vec![0u8; chunk_frames * 2 * width];
    let mut carry: Vec<u8> = Vec::new();
    let (mut phase, mut prev) = (0f64, None);
    let mut pacer = Pacer::new(rate);
    while !sink.stopped() {
        match input.read(&mut buf) {
            Ok(0) => {
                sink.done.store(true, Ordering::Relaxed);
                break;
            }
            Ok(n) => {
                carry.extend_from_slice(&buf[..n]);
                let frame = 2 * width;
                let whole = carry.len() / frame * frame;
                let frames = decode(&carry[..whole], bits, 2);
                carry.drain(..whole);
                let count = frames.len();
                push_resampled(&frames, rate, &mut phase, &mut prev, sink);
                pacer.advance(count, sink);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                sink.fail(format!("cannot read stdin: {e}"));
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn wait_error(capture: &Capture) -> String {
        for _ in 0..100 {
            if let Some(error) = capture.error() {
                return error;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("no capture error after 5s");
    }

    fn wav_header(format: u16, channels: u16, rate: u32, bits: u16, data_len: u32) -> Vec<u8> {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&format.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * channels as u32 * (bits as u32 / 8)).to_le_bytes());
        wav.extend_from_slice(&(channels * (bits / 8)).to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav
    }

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
        assert!(
            (total as f64 - want).abs() < 2.,
            "total {total} want {want}"
        );
        assert!(phase > -1. && phase < 0.);
    }
    #[test]
    fn decode_formats_and_mono() {
        assert_eq!(
            decode(&[0, 128, 255], 8, 1),
            [[-32768, -32768], [0, 0], [32512, 32512]]
        );
        assert_eq!(decode(&[0, 64, 0, 192], 16, 2), [[16384, -16384]]);
        assert_eq!(decode(&[0, 0, 64], 24, 1), [[16384, 16384]]);
        assert_eq!(decode(&[0, 0, 0, 64], 32, 1), [[16384, 16384]]);
        // The fifo decoder must not read 24-bit samples as 16-bit.
        assert_eq!(
            decode_fifo(&[0, 0, 64, 0, 0, 192], 24),
            [[16384, -16384]]
        );
        assert_eq!(decode_fifo(&[64, 192], 8), [[16384, -16384]]);
        assert_eq!(
            decode_float(&0.5f32.to_le_bytes(), 32, 1),
            [[16383, 16383]]
        );
        assert_eq!(
            decode_float(&(-1.5f64).to_le_bytes(), 64, 1),
            [[-32767, -32767]]
        );
    }
    #[test]
    fn wav_file_loops_through_capture() {
        let path = std::env::temp_dir().join("omni-cava-file-test.wav");
        let frames = 4800usize;
        let mut wav = wav_header(1, 2, 48000, 16, frames as u32 * 4);
        for i in 0..frames {
            let v = ((i as f32 * 0.1).sin() * 20000.) as i16;
            wav.extend_from_slice(&v.to_le_bytes());
            wav.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&path, wav).unwrap();
        let capture = Capture::start("file".into(), path.as_os_str().into(), 44100, 16);
        thread::sleep(Duration::from_millis(300));
        let mut data = Vec::new();
        capture.take(&mut data);
        capture.stop();
        assert!(data.len() > 1000, "got {} frames", data.len());
        assert!(peak(&data) > 10000);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn missing_file_and_fifo_are_errors() {
        let capture = Capture::start(
            "file".into(),
            "/nonexistent/omni-cava-no-such.wav".into(),
            48000,
            16,
        );
        let error = wait_error(&capture);
        assert!(error.contains("omni-cava-no-such.wav"), "{error}");
        assert!(capture.done());
        let capture = Capture::start(
            "fifo".into(),
            "/nonexistent/omni-cava-no-such.fifo".into(),
            48000,
            16,
        );
        let error = wait_error(&capture);
        assert!(error.contains("does not exist"), "{error}");
    }
    #[test]
    fn directory_sources_are_errors() {
        let dir = std::env::temp_dir();
        let capture = Capture::start("fifo".into(), dir.as_os_str().into(), 48000, 16);
        assert!(wait_error(&capture).contains("not a fifo"));
        let capture = Capture::start("file".into(), dir.as_os_str().into(), 48000, 16);
        assert!(wait_error(&capture).contains("directory"));
    }
    #[test]
    fn explicit_alsa_bad_device_is_an_error() {
        // With libasound present the device open fails; without it the
        // backend is reported unavailable. Either way it must not retry
        // in silence, and libasound must not print to stderr.
        let capture = Capture::start(
            "alsa".into(),
            "omni_cava_no_such_device_xyz".into(),
            48000,
            16,
        );
        let error = wait_error(&capture);
        assert!(error.contains("alsa") || error.contains("ALSA") || error.contains("device"), "{error}");
    }
    #[test]
    fn wav_chunks_any_order_and_float() {
        // data before fmt, float32 samples.
        let mut wav = Vec::new();
        let samples = [0.5f32, -0.5, 0.25, -0.25];
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&100u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEdata");
        wav.extend_from_slice(&16u32.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&3u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 8).to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(&32u16.to_le_bytes());
        let info = parse_wav(&mut Cursor::new(wav), 64).unwrap();
        assert!(info.float && info.bits == 32 && info.channels == 2 && info.rate == 44100);
        assert_eq!((info.offset, info.length), (20, 16));
    }
    #[test]
    fn wav_extensible_pcm() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&100u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(&0xfffeu16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&(48000u32 * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        wav.extend_from_slice(&24u16.to_le_bytes()); // valid bits
        wav.extend_from_slice(&3u32.to_le_bytes()); // channel mask
        wav.extend_from_slice(&1u16.to_le_bytes()); // SubFormat: PCM
        wav.extend_from_slice(&[
            0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&6u32.to_le_bytes());
        wav.extend_from_slice(&[0; 6]);
        let len = wav.len() as u64;
        let info = parse_wav(&mut Cursor::new(wav), len).unwrap();
        assert!(!info.float && info.bits == 24 && info.length == 6);
    }
    #[test]
    fn broken_wav_is_an_error_not_raw_noise() {
        for (name, wav) in [
            ("truncated header", b"RIFF\x24\x00".to_vec()),
            ("not wave", b"RIFF\x24\x00\x00\x00AVI ".to_vec()),
            (
                "missing data",
                wav_header(1, 2, 48000, 16, 0)[..36].to_vec(),
            ),
            ("a-law", {
                let mut w = wav_header(6, 1, 8000, 8, 4);
                w.extend_from_slice(&[0; 4]);
                w
            }),
            ("rate 1", {
                let mut w = wav_header(1, 2, 1, 16, 4);
                w.extend_from_slice(&[0; 4]);
                w
            }),
            ("12-bit pcm", {
                let mut w = wav_header(1, 2, 48000, 12, 4);
                w.extend_from_slice(&[0; 4]);
                w
            }),
        ] {
            let len = wav.len() as u64;
            assert!(
                parse_wav(&mut Cursor::new(wav), len).is_err(),
                "{name} must be rejected"
            );
        }
        // Through Capture, a broken WAV surfaces as a fatal error.
        let path = std::env::temp_dir().join("omni-cava-broken-test.wav");
        std::fs::write(&path, b"RIFF\x24\x00\x00\x00WAVEfmt ").unwrap();
        let capture = Capture::start("file".into(), path.as_os_str().into(), 48000, 16);
        let error = wait_error(&capture);
        assert!(error.contains("WAV"), "{error}");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn stdin_pacing_keeps_fast_pipe_samples() {
        // 4800 stereo frames delivered instantly at 48000 Hz: pacing
        // must stretch this to about 100 ms and lose nothing.
        let mut bytes = Vec::new();
        for i in 0..4800i16 {
            bytes.extend_from_slice(&i.to_le_bytes());
            bytes.extend_from_slice(&i.to_le_bytes());
        }
        let capture = Capture::default();
        let started = Instant::now();
        stdin_from(Cursor::new(bytes), 48000, 16, &capture);
        let elapsed = started.elapsed();
        let mut data = Vec::new();
        capture.take(&mut data);
        assert_eq!(data.len(), 4800);
        assert!(capture.done() && capture.error().is_none());
        assert!(elapsed >= Duration::from_millis(80), "elapsed {elapsed:?}");
    }
    #[test]
    fn pacer_clock_starts_at_first_chunk() {
        let capture = Capture::default();
        let mut pacer = Pacer::new(48000);
        // Writer takes its time before the first bytes arrive.
        thread::sleep(Duration::from_millis(150));
        let started = Instant::now();
        pacer.advance(512, &capture);
        pacer.advance(512, &capture);
        assert!(
            started.elapsed() >= Duration::from_millis(15),
            "pacer burst instead of pacing: {:?}",
            started.elapsed()
        );
    }
    #[test]
    fn stopped_fifo_reader_releases_the_fifo() {
        let path = std::env::temp_dir().join("omni-cava-stop-test.fifo");
        let _ = std::fs::remove_file(&path);
        let c = CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let first = Capture::start("fifo".into(), path.as_os_str().into(), 48000, 16);
        thread::sleep(Duration::from_millis(200));
        first.stop();
        thread::sleep(Duration::from_millis(200));
        let second = Capture::start("fifo".into(), path.as_os_str().into(), 48000, 16);
        thread::sleep(Duration::from_millis(200));
        let mut data = Vec::new();
        for _ in 0..20 {
            {
                use std::io::Write;
                if let Ok(mut w) = std::fs::OpenOptions::new().write(true).open(&path) {
                    let _ = w.write_all(&[0xff; 4096]);
                }
            }
            thread::sleep(Duration::from_millis(100));
            second.take(&mut data);
            if !data.is_empty() {
                break;
            }
        }
        second.stop();
        assert!(!data.is_empty(), "new reader got no audio");
        let mut stale = Vec::new();
        first.take(&mut stale);
        assert!(
            stale.is_empty(),
            "stopped reader stole {} frames",
            stale.len()
        );
        std::fs::remove_file(path).unwrap();
    }
}
