mod audio;
mod config;
mod render;
mod spectrum;
mod terminal;

use config::Config;
use render::{Canvas, PALETTES, Rgb, palette, palette_index};
use spectrum::{Analyzer, Channels};
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, OpenOptionsExt},
        io::FromRawFd,
    },
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};
use terminal::{Event, Terminal};

const PALETTE: [Rgb; 8] = [
    [0, 0, 0],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [0, 0, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

fn cycle(current: Option<Rgb>) -> Rgb {
    let next = current
        .and_then(|c| PALETTE.iter().position(|&p| p == c))
        .map_or(0, |i| (i + 1) % PALETTE.len());
    PALETTE[next]
}

fn raw_frame(cfg: &Config, bars: &[f32], out: &mut Vec<u8>) {
    out.clear();
    if cfg.data_format == "ascii" {
        for &v in bars {
            let n = (v.clamp(0., 1.) * cfg.ascii_range as f32).round() as u32;
            out.extend_from_slice(n.to_string().as_bytes());
            out.push(cfg.bar_delim);
        }
        out.push(cfg.frame_delim);
    } else if cfg.bit_format == 8 {
        out.extend(bars.iter().map(|&v| (v.clamp(0., 1.) * 255.).round() as u8));
    } else {
        for &v in bars {
            let n = (v.clamp(0., 1.) * 65535.).round() as u16;
            out.extend_from_slice(&n.to_le_bytes());
        }
    }
}

fn open_raw(target: &Path) -> io::Result<(File, Option<File>)> {
    if target == Path::new("/dev/stdout") {
        let fd = unsafe { libc::dup(1) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok((unsafe { File::from_raw_fd(fd) }, None));
    }
    match std::fs::metadata(target) {
        // An existing fifo is used as a fifo. The keepalive read end
        // stops writes from failing with EPIPE between readers.
        Ok(meta) if meta.file_type().is_fifo() => {
            let path = std::ffi::CString::new(target.as_os_str().as_bytes())
                .map_err(|_| io::Error::other("invalid raw_target"))?;
            unsafe {
                let keep = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK);
                if keep < 0 {
                    return Err(io::Error::last_os_error());
                }
                let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK);
                if fd < 0 {
                    let e = io::Error::last_os_error();
                    libc::close(keep);
                    return Err(e);
                }
                Ok((File::from_raw_fd(fd), Some(File::from_raw_fd(keep))))
            }
        }
        // A regular file target starts empty; without truncation the
        // tail of a previous, longer run would survive the new frames.
        Ok(meta) if meta.is_file() => OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(target)
            .map(|file| (file, None)),
        // Devices and the like are written as they are.
        Ok(_) => OpenOptions::new()
            .write(true)
            .open(target)
            .map(|file| (file, None)),
        // A missing target becomes a plain file. Creating a fifo here
        // surprised anyone who just wanted frames in a file, and a
        // fifo with no reader blocks or drops the output.
        Err(e) if e.kind() == io::ErrorKind::NotFound => OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(target)
            .map(|file| (file, None)),
        Err(e) => Err(e),
    }
}

// Report a broken config once per file change, not on every poll or
// every press of r, and never panic on a closed stderr.
fn report_reload_error(
    reported: &mut Option<Option<std::time::SystemTime>>,
    stamp: Option<std::time::SystemTime>,
    error: &str,
) {
    if *reported != Some(stamp) {
        let _ = writeln!(io::stderr().lock(), "omni-cava: {error}");
        *reported = Some(stamp);
    }
}

fn config_stamp(cfg: &Config) -> Option<std::time::SystemTime> {
    cfg.path
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| meta.modified().ok())
}

fn run(mut cfg: Config) -> io::Result<()> {
    let raw = cfg.output == "raw";
    // Start capture first: a missing file, fifo or backend is known
    // synchronously and reported without taking over the terminal.
    // Later fatal errors return through the loop; the terminal is
    // restored by drop before main prints them.
    let mut capture = audio::Capture::start(
        cfg.method.clone(),
        cfg.source.clone(),
        cfg.sample_rate,
        cfg.sample_bits,
    );
    if let Some(error) = capture.error() {
        return Err(io::Error::other(error));
    }
    let mut tty = match Terminal::open(!cfg.levels && !raw) {
        Ok(tty) => tty,
        Err(e) => {
            capture.stop();
            return Err(e);
        }
    };
    let mut samples = Vec::with_capacity(8192);
    if cfg.levels {
        let mut stderr = io::stderr().lock();
        loop {
            if matches!(
                tty.wait(Instant::now() + Duration::from_millis(100))?,
                Event::Quit
            ) {
                return Ok(());
            }
            capture.take(&mut samples);
            if let Some(error) = capture.error() {
                return Err(io::Error::other(error));
            }
            if !(capture.done() && samples.is_empty()) {
                // A closed stderr must not panic the logger.
                let _ = writeln!(
                    stderr,
                    "frames={} peak={}",
                    samples.len(),
                    audio::peak(&samples)
                );
                let _ = stderr.flush();
            }
            if capture.done() {
                return Ok(());
            }
        }
    }
    let (mut raw_out, mut _keepalive) = if raw {
        let (f, k) = open_raw(&cfg.raw_target)?;
        (Some(f), k)
    } else {
        (None, None)
    };
    let mut out = io::stdout().lock();
    let mut frame = Vec::new();
    let mut stereo = cfg.spectrum.channels == Channels::Stereo;
    let mut interval = Duration::from_secs_f64(1. / cfg.fps as f64);
    let mut size = tty.size()?;
    let bar_count = |cfg: &Config, size: (usize, usize)| -> usize {
        if cfg.output == "raw" {
            if cfg.view.bars == 0 {
                if cfg.spectrum.channels == Channels::Stereo {
                    1024
                } else {
                    512
                }
            } else {
                cfg.view.bars
            }
        } else {
            Canvas::new(
                size.0,
                size.1,
                &cfg.view,
                cfg.spectrum.channels == Channels::Stereo,
            )
            .count
        }
    };
    let mut canvas = Canvas::new(size.0, size.1, &cfg.view, stereo);
    let mut analyzer = Analyzer::new(&cfg.spectrum, bar_count(&cfg, size));
    let mut last = Instant::now();
    let mut next = last;
    let mut stamp = config_stamp(&cfg);
    let mut reported_stamp = None;
    let mut hot_check = Instant::now();
    loop {
        let deadline = if cfg.path.is_some() {
            next.min(hot_check)
        } else {
            next
        };
        let mut event = tty.wait(deadline)?;
        // Hot reload: poll the config file stamp a few times a second
        // and take the same path as the r key when it changes. The
        // stamp is watched even with hot_reload = 0, otherwise editing
        // it to 1 could never take effect; whether the change is
        // applied is decided in the Reload arm.
        let mut hot = false;
        if cfg.path.is_some() && Instant::now() >= hot_check {
            hot_check = Instant::now() + Duration::from_millis(250);
            let now_stamp = config_stamp(&cfg);
            if now_stamp != stamp && matches!(event, Event::Frame) {
                stamp = now_stamp;
                event = Event::Reload;
                hot = true;
            }
        }
        let mut rebuild = false;
        match event {
            Event::Quit => return Ok(()),
            Event::Gain(factor) => {
                cfg.spectrum.sensitivity = (cfg.spectrum.sensitivity * factor).clamp(0.01, 10000.)
            }
            Event::Bars(delta) => {
                cfg.view.bars = canvas
                    .count
                    .saturating_add_signed(delta)
                    .clamp(if stereo { 2 } else { 1 }, 512);
                rebuild = true;
            }
            Event::Reload => {
                match cfg.reload() {
                    Ok(new) => {
                        // The r key always reloads. A file change is
                        // applied when hot reload is on in the current
                        // or the new config (so 0 -> 1 works), unless
                        // --no-hot-reload pinned it off.
                        let apply = !hot
                            || ((cfg.hot_reload || new.hot_reload)
                                && !cfg.hot_reload_forced_off());
                        if apply {
                            let restart = new.method != cfg.method
                                || new.source != cfg.source
                                || new.sample_rate != cfg.sample_rate
                                || new.sample_bits != cfg.sample_bits;
                            let reopen =
                                new.output != cfg.output || new.raw_target != cfg.raw_target;
                            let opened = if reopen && new.output == "raw" {
                                Some(open_raw(&new.raw_target))
                            } else {
                                None
                            };
                            let open_error = match &opened {
                                Some(Err(e)) => Some(format!(
                                    "cannot open raw_target {}: {e}",
                                    new.raw_target.display()
                                )),
                                _ => None,
                            };
                            let screen_ok =
                                !reopen || new.output == "raw" || io::stdout().is_terminal();
                            if screen_ok && open_error.is_none() {
                                cfg = new;
                                if restart {
                                    capture.stop();
                                    capture = audio::Capture::start(
                                        cfg.method.clone(),
                                        cfg.source.clone(),
                                        cfg.sample_rate,
                                        cfg.sample_bits,
                                    );
                                }
                                if reopen {
                                    match opened {
                                        Some(Ok((f, k))) => {
                                            raw_out = Some(f);
                                            _keepalive = k;
                                        }
                                        _ => {
                                            raw_out = None;
                                            _keepalive = None;
                                        }
                                    }
                                    let _ = tty.set_screen(!cfg.levels && cfg.output != "raw");
                                }
                                interval = Duration::from_secs_f64(1. / cfg.fps as f64);
                                stamp = config_stamp(&cfg);
                                reported_stamp = None;
                                rebuild = true;
                            } else {
                                let error = open_error.unwrap_or_else(|| {
                                    "cannot switch to terminal output: stdout is not a terminal"
                                        .into()
                                });
                                report_reload_error(
                                    &mut reported_stamp,
                                    config_stamp(&cfg),
                                    &error,
                                );
                            }
                        }
                    }
                    Err(e) => {
                        // Keep the old config and say why, once per
                        // change. With hot reload off in both the
                        // current config and the broken edit, the
                        // error stays silent until r.
                        if !hot
                            || cfg.hot_reload
                            || (cfg.file_hot_reload_hint() && !cfg.hot_reload_forced_off())
                        {
                            report_reload_error(&mut reported_stamp, config_stamp(&cfg), &e);
                        }
                    }
                }
            }
            Event::ReloadColors => match cfg.reload() {
                Ok(new) => {
                    cfg.view.background = new.view.background;
                    cfg.view.foreground = new.view.foreground;
                    cfg.view.gradient = new.view.gradient;
                    cfg.view.horizontal = new.view.horizontal;
                    reported_stamp = None;
                    rebuild = true;
                }
                Err(e) => {
                    report_reload_error(&mut reported_stamp, config_stamp(&cfg), &e);
                }
            },
            Event::CycleForeground => {
                cfg.view.foreground = Some(cycle(cfg.view.foreground));
                cfg.view.gradient.clear();
                cfg.view.horizontal.clear();
                rebuild = true;
            }
            Event::CycleBackground => {
                cfg.view.background = Some(cycle(cfg.view.background));
                rebuild = true;
            }
            Event::Orientation => {
                cfg.view.orientation = cfg.view.orientation.next();
                rebuild = true;
            }
            Event::Mode => {
                cfg.view.mode = cfg.view.mode.next();
                rebuild = true;
            }
            Event::Palette => {
                let next = palette_index(&cfg.view.gradient)
                    .map_or(0, |i| (i + 1) % PALETTES.len());
                cfg.view.gradient = palette(PALETTES[next]).unwrap();
                cfg.view.horizontal.clear();
                rebuild = true;
            }
            Event::Layout => {
                let layout = cfg.view.layout.next();
                cfg.view.layout = layout;
                cfg.spectrum.layout = layout;
                rebuild = true;
            }
            Event::Peaks => {
                cfg.view.peaks = !cfg.view.peaks;
                rebuild = true;
            }
            Event::Resume => {
                // Back from Ctrl+Z: redraw everything and do not let
                // the suspended time count as one huge frame.
                rebuild = true;
                last = Instant::now();
                next = last;
            }
            Event::Frame => (),
        }
        let current = tty.size()?;
        if rebuild || current != size {
            size = current;
            stereo = cfg.spectrum.channels == Channels::Stereo;
            let mut new_canvas = Canvas::new(size.0, size.1, &cfg.view, stereo);
            new_canvas.inherit_peaks(&canvas);
            canvas = new_canvas;
            analyzer.reconfigure(&cfg.spectrum, bar_count(&cfg, size));
        }
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().max(0.0001);
        last = now;
        capture.take(&mut samples);
        if let Some(error) = capture.error() {
            return Err(io::Error::other(error));
        }
        if capture.done() && samples.is_empty() {
            return Ok(());
        }
        let bars = analyzer.tick(&samples, dt, &cfg.spectrum);
        if let Some(file) = &mut raw_out {
            raw_frame(&cfg, bars, &mut frame);
            match file.write_all(&frame).and_then(|()| file.flush()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        } else {
            canvas.draw(bars, &cfg.view, dt, &mut out)?;
        }
        let period = if analyzer.idle() {
            interval.max(Duration::from_millis(20))
        } else {
            interval
        };
        if next <= now {
            next += period;
        }
        if next <= now {
            next = now + period;
        }
    }
}
fn main() -> ExitCode {
    match Config::cli().and_then(|cfg| match cfg {
        Some(c) => run(c).map_err(|e| e.to_string()),
        None => Ok(()),
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr().lock(), "omni-cava: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raw_formats_match_original() {
        let mut cfg = Config::default();
        let mut out = Vec::new();
        raw_frame(&cfg, &[0., 0.5, 1.], &mut out);
        assert_eq!(out, [0, 0, 0x00, 0x80, 0xff, 0xff]);
        cfg.bit_format = 8;
        raw_frame(&cfg, &[0., 1.], &mut out);
        assert_eq!(out, [0, 255]);
        cfg.data_format = "ascii".into();
        cfg.ascii_range = 100;
        raw_frame(&cfg, &[0., 0.5, 1.], &mut out);
        assert_eq!(out, b"0;50;100;\n");
    }
    #[test]
    fn raw_regular_file_is_truncated() {
        let path = std::env::temp_dir().join("omni-cava-raw-test.txt");
        std::fs::write(&path, vec![b'X'; 100_000]).unwrap();
        let (mut file, keepalive) = open_raw(&path).unwrap();
        assert!(keepalive.is_none());
        file.write_all(b"1;2;\n").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"1;2;\n");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn raw_missing_target_becomes_regular_file() {
        let path = std::env::temp_dir().join(format!(
            "omni-cava-raw-missing-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let (mut file, keepalive) = open_raw(&path).unwrap();
        assert!(keepalive.is_none());
        file.write_all(b"1;2;\n").unwrap();
        drop(file);
        let meta = std::fs::metadata(&path).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_fifo());
        assert_eq!(std::fs::read(&path).unwrap(), b"1;2;\n");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn raw_existing_fifo_is_used_as_fifo() {
        use std::io::Read;
        let path = std::env::temp_dir().join(format!(
            "omni-cava-raw-fifo-{}.fifo",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (mut file, keepalive) = open_raw(&path).unwrap();
        let mut keepalive = keepalive.expect("fifo target keeps a read end");
        file.write_all(b"3;4;\n").unwrap();
        let mut got = [0u8; 5];
        keepalive.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"3;4;\n");
        drop(file);
        drop(keepalive);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn raw_non_utf8_target() {
        use std::os::unix::ffi::OsStringExt;
        let mut name = format!("omni-cava-raw-{}-", std::process::id()).into_bytes();
        name.extend_from_slice(b"\xff.txt");
        let name = std::ffi::OsString::from_vec(name);
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let (mut file, _) = open_raw(&path).unwrap();
        file.write_all(b"x").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
        std::fs::remove_file(path).unwrap();
    }
}
