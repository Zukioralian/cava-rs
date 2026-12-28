mod audio;
mod config;
mod render;
mod spectrum;
mod terminal;

use config::Config;
use render::{Canvas, Rgb};
use spectrum::{Analyzer, Channels};
use std::{
    fs::File,
    io::{self, IsTerminal, Write},
    os::unix::io::FromRawFd,
    process::ExitCode,
    time::{Duration, Instant},
};
use terminal::{Event, Terminal};

const PALETTE: [Rgb; 8] = [
    [0, 0, 0], [255, 0, 0], [0, 255, 0], [255, 255, 0],
    [0, 0, 255], [255, 0, 255], [0, 255, 255], [255, 255, 255],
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

fn open_raw(target: &str) -> io::Result<(File, Option<File>)> {
    if target == "/dev/stdout" {
        let fd = unsafe { libc::dup(1) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok((unsafe { File::from_raw_fd(fd) }, None));
    }
    let path = std::ffi::CString::new(target).map_err(|_| io::Error::other("invalid raw_target"))?;
    // A regular file target starts empty; without O_TRUNC the tail of a
    // previous, longer run would survive after the new frames.
    if std::fs::metadata(target).is_ok_and(|m| m.is_file()) {
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_TRUNC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok((unsafe { File::from_raw_fd(fd) }, None));
    }
    unsafe {
        if libc::access(path.as_ptr(), libc::F_OK) != 0 && libc::mkfifo(path.as_ptr(), 0o664) != 0 {
            return Err(io::Error::last_os_error());
        }
        let keep = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK);
        if keep < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK | libc::O_CREAT, 0o644);
        if fd < 0 {
            let e = io::Error::last_os_error();
            libc::close(keep);
            return Err(e);
        }
        Ok((File::from_raw_fd(fd), Some(File::from_raw_fd(keep))))
    }
}

fn run(mut cfg: Config) -> io::Result<()> {
    let raw = cfg.output == "raw";
    let mut tty = Terminal::open(!cfg.levels && !raw)?;
    let mut capture = audio::Capture::start(cfg.method.clone(), cfg.source.clone(), cfg.sample_rate, cfg.sample_bits);
    let mut samples = Vec::with_capacity(8192);
    if cfg.levels {
        while !matches!(tty.wait(Instant::now() + Duration::from_millis(100))?, Event::Quit) {
            capture.take(&mut samples);
            eprintln!("frames={} peak={}", samples.len(), audio::peak(&samples));
        }
        return Ok(());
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
                if cfg.spectrum.channels == Channels::Stereo { 1024 } else { 512 }
            } else { cfg.view.bars }
        } else {
            Canvas::new(size.0, size.1, &cfg.view, cfg.spectrum.channels == Channels::Stereo).count
        }
    };
    let mut canvas = Canvas::new(size.0, size.1, &cfg.view, stereo);
    let mut analyzer = Analyzer::new(&cfg.spectrum, bar_count(&cfg, size));
    let mut last = Instant::now();
    let mut next = last;
    loop {
        let event = tty.wait(next)?;
        let mut rebuild = false;
        match event {
            Event::Quit => return Ok(()),
            Event::Gain(factor) => {
                cfg.spectrum.sensitivity = (cfg.spectrum.sensitivity * factor).clamp(0.01, 10000.)
            }
            Event::Bars(delta) => {
                cfg.view.bars = canvas.count.saturating_add_signed(delta).clamp(if stereo { 2 } else { 1 }, 512);
                rebuild = true;
            }
            Event::Reload => {
                if let Ok(new) = cfg.reload() {
                    let restart = new.method != cfg.method || new.source != cfg.source
                        || new.sample_rate != cfg.sample_rate || new.sample_bits != cfg.sample_bits;
                    let reopen = new.output != cfg.output || new.raw_target != cfg.raw_target;
                    let opened = if reopen && new.output == "raw" {
                        open_raw(&new.raw_target).ok()
                    } else {
                        None
                    };
                    let screen_ok = !reopen || new.output == "raw" || io::stdout().is_terminal();
                    if screen_ok && (!reopen || new.output != "raw" || opened.is_some()) {
                        cfg = new;
                        if restart {
                            capture.stop();
                            capture = audio::Capture::start(cfg.method.clone(), cfg.source.clone(), cfg.sample_rate, cfg.sample_bits);
                        }
                        if reopen {
                            match opened {
                                Some((f, k)) => { raw_out = Some(f); _keepalive = k; }
                                None => { raw_out = None; _keepalive = None; }
                            }
                            let _ = tty.set_screen(!cfg.levels && cfg.output != "raw");
                        }
                        interval = Duration::from_secs_f64(1. / cfg.fps as f64);
                        rebuild = true;
                    }
                }
            }
            Event::ReloadColors => {
                if let Ok(new) = cfg.reload() {
                    cfg.view.background = new.view.background;
                    cfg.view.foreground = new.view.foreground;
                    cfg.view.gradient = new.view.gradient;
                    cfg.view.horizontal = new.view.horizontal;
                    rebuild = true;
                }
            }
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
            Event::Frame => (),
        }
        let current = tty.size()?;
        if rebuild || current != size {
            size = current;
            stereo = cfg.spectrum.channels == Channels::Stereo;
            canvas = Canvas::new(size.0, size.1, &cfg.view, stereo);
            let count = bar_count(&cfg, size);
            if count != analyzer.bar_count() || rebuild {
                analyzer = Analyzer::new(&cfg.spectrum, count);
            }
        }
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().max(0.0001);
        last = now;
        capture.take(&mut samples);
        let bars = analyzer.tick(&samples, dt, &cfg.spectrum);
        if let Some(file) = &mut raw_out {
            raw_frame(&cfg, bars, &mut frame);
            match file.write_all(&frame).and_then(|()| file.flush()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        } else {
            canvas.draw(bars, &cfg.view, &mut out)?;
        }
        let period = if analyzer.idle() { interval.max(Duration::from_millis(20)) } else { interval };
        if next <= now { next += period; }
        if next <= now { next = now + period; }
    }
}
fn main() -> ExitCode {
    match Config::cli().and_then(|cfg| match cfg {
        Some(c) => run(c).map_err(|e| e.to_string()),
        None => Ok(()),
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("omni-cava: {e}");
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
        let (mut file, keepalive) = open_raw(path.to_str().unwrap()).unwrap();
        assert!(keepalive.is_none());
        file.write_all(b"1;2;\n").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"1;2;\n");
        std::fs::remove_file(path).unwrap();
    }
}
