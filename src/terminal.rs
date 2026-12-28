use std::{
    io::{self, IsTerminal, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

pub struct Terminal {
    saved: Option<libc::termios>,
    screen: bool,
    escape: u8,
}

pub enum Event {
    Quit,
    Frame,
    Gain(f32),
    Bars(isize),
    Reload,
    ReloadColors,
    CycleForeground,
    CycleBackground,
    Orientation,
}

impl Terminal {
    pub fn open(screen: bool) -> io::Result<Self> {
        if screen && !io::stdout().is_terminal() {
            return Err(io::Error::other(
                "stdout is not a terminal; use --levels for logging",
            ));
        }
        let mut tty = Self {
            saved: None,
            screen: false,
            escape: 0,
        };
        // Do not call terminal or allocation functions from a signal handler.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = stop as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                if libc::sigaction(sig, &action, std::ptr::null_mut()) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if io::stdin().is_terminal() {
                let mut mode = std::mem::zeroed();
                if libc::tcgetattr(0, &mut mode) < 0 {
                    return Err(io::Error::last_os_error());
                }
                tty.saved = Some(mode);
                mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
                mode.c_iflag &= !libc::IXON;
                mode.c_cc[libc::VMIN] = 1;
                mode.c_cc[libc::VTIME] = 0;
                if libc::tcsetattr(0, libc::TCSANOW, &mode) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        tty.set_screen(screen)?;
        Ok(tty)
    }
    // Reload can switch between raw and terminal output mid-run.
    pub fn set_screen(&mut self, screen: bool) -> io::Result<()> {
        if screen == self.screen {
            return Ok(());
        }
        if screen && !io::stdout().is_terminal() {
            return Err(io::Error::other(
                "stdout is not a terminal; use --levels for logging",
            ));
        }
        let mut out = io::stdout().lock();
        out.write_all(if screen {
            b"\x1b[?1049h\x1b[?25l\x1b[?7l".as_slice()
        } else {
            b"\x1b[?2026l\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l".as_slice()
        })?;
        out.flush()?;
        self.screen = screen;
        Ok(())
    }
    pub fn size(&self) -> io::Result<(usize, usize)> {
        let mut w: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut w) } < 0 {
            return Ok((80, 24));
        }
        Ok((w.ws_col.max(1) as usize, w.ws_row.max(1) as usize))
    }
    pub fn wait(&mut self, deadline: Instant) -> io::Result<Event> {
        let mut p = libc::pollfd {
            fd: if self.saved.is_some() { 0 } else { -1 },
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if STOP.load(Ordering::Relaxed) {
                return Ok(Event::Quit);
            }
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_micros()
                .div_ceil(1000);
            // Bound exit latency if a signal was delivered on the capture thread.
            let ready = unsafe { libc::poll(&mut p, 1, ms.min(100) as i32) };
            if ready == 0 {
                if Instant::now() >= deadline {
                    return Ok(Event::Frame);
                }
                continue;
            }
            if ready < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let mut buf = [0u8; 64];
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return Ok(Event::Quit);
            }
            let mut event = None;
            for &key in &buf[..n as usize] {
                let prev = std::mem::take(&mut self.escape);
                match (prev, key) {
                    (_, b'q' | 3) => return Ok(Event::Quit),
                    (0, b'r') => event = Some(Event::Reload),
                    (0, b'c') => event = Some(Event::ReloadColors),
                    (0, b'f') => event = Some(Event::CycleForeground),
                    (0, b'b') => event = Some(Event::CycleBackground),
                    (0, b'o') => event = Some(Event::Orientation),
                    (_, 27) => self.escape = 1,
                    (1, b'[' | b'O') => self.escape = 2,
                    (2, b'A') => event = Some(Event::Gain(1.05)),
                    (2, b'B') => event = Some(Event::Gain(1. / 1.05)),
                    (2, b'C') => event = Some(Event::Bars(2)),
                    (2, b'D') => event = Some(Event::Bars(-2)),
                    _ => (),
                }
            }
            if let Some(e) = event {
                return Ok(e);
            }
        }
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, saved) };
        }
        if self.screen {
            let mut out = io::stdout().lock();
            let _ = out.write_all(b"\x1b[?2026l\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l");
            let _ = out.flush();
        }
    }
}
