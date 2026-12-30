use std::{
    io::{self, IsTerminal, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

// Set by the SIGTSTP handler; the wait loop performs the actual
// suspend so the terminal can be restored first. In raw mode Ctrl+Z
// arrives as byte 26 instead of a signal and takes the same path.
static SUSPEND: AtomicBool = AtomicBool::new(false);
extern "C" fn suspend_requested(_: i32) {
    SUSPEND.store(true, Ordering::Relaxed);
}

fn install_suspend_handler() -> io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = suspend_requested as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGTSTP, &action, std::ptr::null_mut()) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

const ENTER_SCREEN: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?7l";
const LEAVE_SCREEN: &[u8] = b"\x1b[?2026l\x1b[0m\x1b[?7h\x1b[?25h\x1b[?1049l";

pub struct Terminal {
    saved: Option<libc::termios>,
    screen: bool,
    escape: u8,
}

#[derive(Debug, PartialEq)]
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
    Mode,
    Palette,
    Layout,
    Peaks,
    // Returned after Ctrl+Z / fg: the screen was restored and taken
    // over again, so the caller must redraw from scratch.
    Resume,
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
            install_suspend_handler()?;
            if io::stdin().is_terminal() {
                let mut mode = std::mem::zeroed();
                if libc::tcgetattr(0, &mut mode) < 0 {
                    return Err(io::Error::last_os_error());
                }
                tty.saved = Some(mode);
                tty.apply_raw()?;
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
        out.write_all(if screen { ENTER_SCREEN } else { LEAVE_SCREEN })?;
        out.flush()?;
        self.screen = screen;
        Ok(())
    }

    fn apply_raw(&self) -> io::Result<()> {
        if let Some(saved) = &self.saved {
            let mut mode = *saved;
            mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            mode.c_iflag &= !libc::IXON;
            mode.c_cc[libc::VMIN] = 1;
            mode.c_cc[libc::VTIME] = 0;
            if unsafe { libc::tcsetattr(0, libc::TCSANOW, &mode) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    // Ctrl+Z: give the terminal back exactly as it was found, stop
    // the process with the default SIGTSTP disposition, and take the
    // terminal over again when the shell foregrounds us with fg.
    fn suspend(&mut self) -> io::Result<Event> {
        SUSPEND.store(false, Ordering::Relaxed);
        let screen = self.screen;
        if screen {
            self.set_screen(false)?;
        }
        if let Some(saved) = &self.saved {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, saved) };
        }
        unsafe {
            libc::signal(libc::SIGTSTP, libc::SIG_DFL);
            libc::raise(libc::SIGTSTP);
        }
        // Resumed by fg (SIGCONT). If SIGTSTP was blocked or ignored,
        // raise returned at once and this simply re-enters raw mode.
        SUSPEND.store(false, Ordering::Relaxed);
        install_suspend_handler()?;
        self.apply_raw()?;
        self.escape = 0;
        if screen {
            self.set_screen(true)?;
        }
        Ok(Event::Resume)
    }

    // One input byte to an event, tracking escape sequences. Byte 26
    // is Ctrl+Z in raw mode, where ISIG is off and no signal arrives.
    fn feed(&mut self, key: u8) -> Option<Event> {
        let prev = std::mem::take(&mut self.escape);
        match (prev, key) {
            (_, b'q' | 3) => Some(Event::Quit),
            (0, 26) => {
                SUSPEND.store(true, Ordering::Relaxed);
                None
            }
            (0, b'r') => Some(Event::Reload),
            (0, b'c') => Some(Event::ReloadColors),
            (0, b'f') => Some(Event::CycleForeground),
            (0, b'b') => Some(Event::CycleBackground),
            (0, b'o') => Some(Event::Orientation),
            (0, b'm') => Some(Event::Mode),
            (0, b'p') => Some(Event::Palette),
            (0, b's') => Some(Event::Layout),
            (0, b'k') => Some(Event::Peaks),
            (_, 27) => {
                self.escape = 1;
                None
            }
            (1, b'[' | b'O') => {
                self.escape = 2;
                None
            }
            (2, b'A') => Some(Event::Gain(1.05)),
            (2, b'B') => Some(Event::Gain(1. / 1.05)),
            (2, b'C') => Some(Event::Bars(2)),
            (2, b'D') => Some(Event::Bars(-2)),
            _ => None,
        }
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
            if SUSPEND.load(Ordering::Relaxed) {
                return self.suspend();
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
                match self.feed(key) {
                    Some(Event::Quit) => return Ok(Event::Quit),
                    Some(e) => event = Some(e),
                    None => {}
                }
                if SUSPEND.load(Ordering::Relaxed) {
                    return self.suspend();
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
        if self.screen {
            let mut out = io::stdout().lock();
            let _ = out.write_all(LEAVE_SCREEN);
            let _ = out.flush();
        }
        if let Some(saved) = &self.saved {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, saved) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal() -> Terminal {
        Terminal {
            saved: None,
            screen: false,
            escape: 0,
        }
    }

    #[test]
    fn ctrl_z_requests_suspend() {
        let mut tty = terminal();
        SUSPEND.store(false, Ordering::Relaxed);
        assert_eq!(tty.feed(26), None);
        assert!(SUSPEND.load(Ordering::Relaxed));
        SUSPEND.store(false, Ordering::Relaxed);
        assert_eq!(tty.feed(b'q'), Some(Event::Quit));
        assert_eq!(tty.feed(3), Some(Event::Quit));
        assert_eq!(tty.feed(b'p'), Some(Event::Palette));
        // Arrow keys still parse through the escape state.
        assert_eq!(tty.feed(27), None);
        assert_eq!(tty.feed(b'['), None);
        assert_eq!(tty.feed(b'A'), Some(Event::Gain(1.05)));
    }
}
