use crate::{
    render::{Orientation, Rgb, View},
    spectrum::{Channels, Spectrum},
};
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

const HELP: &str = "Usage: omni-cava [options]
  -p, --config PATH     Read a CAVA terminal config
  -h, --help            Show help
  -v, --version         Print version
      --method NAME     auto, pipewire, pulse or fifo
      --source NAME     auto (default output), auto_input, source, sink.monitor or fifo path
      --levels          Log stereo frame count and raw peak (0..32768) to stderr

Config: $XDG_CONFIG_HOME/{omni-cava,cava}/config (default: ~/.config).
Keys: Up/Down sensitivity, Left/Right bar count, r reload config, c reload colors,
      f/b cycle foreground/background, o orientation, q or Ctrl+C quit.";

pub struct Config {
    pub method: String,
    pub source: String,
    pub fps: u32,
    pub levels: bool,
    pub view: View,
    pub spectrum: Spectrum,
    pub path: Option<PathBuf>,
    pub output: String,
    pub raw_target: String,
    pub data_format: String,
    pub bit_format: u32,
    pub ascii_range: u32,
    pub bar_delim: u8,
    pub frame_delim: u8,
    pub sample_rate: u32,
    pub sample_bits: u32,
    cli_method: Option<String>,
    cli_source: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            method: "auto".into(),
            source: "auto".into(),
            fps: 60,
            levels: false,
            view: View::default(),
            spectrum: Spectrum::default(),
            path: None,
            output: "noncurses".into(),
            raw_target: "/dev/stdout".into(),
            data_format: "binary".into(),
            bit_format: 16,
            ascii_range: 1000,
            bar_delim: b';',
            frame_delim: b'\n',
            sample_rate: 0,
            sample_bits: 16,
            cli_method: None,
            cli_source: None,
        }
    }
}

fn config_dir() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn rgb(value: &str) -> Result<Option<Rgb>, String> {
    let color = match value.to_ascii_lowercase().as_str() {
        "default" => return Ok(None),
        "black" => 0x000000,
        "red" => 0xff0000,
        "green" => 0x00ff00,
        "yellow" => 0xffff00,
        "blue" => 0x0000ff,
        "magenta" => 0xff00ff,
        "cyan" => 0x00ffff,
        "white" => 0xffffff,
        s if s.starts_with('#') && s.len() == 7 => {
            u32::from_str_radix(&s[1..], 16).map_err(|_| format!("invalid color {value}"))?
        }
        _ => return Err(format!("invalid color {value}")),
    };
    Ok(Some([(color >> 16) as u8, (color >> 8) as u8, color as u8]))
}

fn scalar(raw: &str) -> &str {
    let s = raw.trim();
    if let Some(quote @ ('\'' | '"')) = s.chars().next() {
        return s[1..].split(quote).next().unwrap().trim();
    }
    let s = s.split(';').next().unwrap();
    let start = usize::from(s.starts_with('#'));
    let end = s[start..].find('#').map_or(s.len(), |i| start + i);
    s[..end].trim()
}

impl Config {
    pub fn cli() -> Result<Option<Self>, String> {
        let mut args = env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned());
        let (mut path, mut method, mut source, mut levels) = (None, None, None, false);
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            let mut value = || {
                inline
                    .map(str::to_owned)
                    .or_else(|| args.next())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("{flag} needs a value"))
            };
            match flag {
                "-p" | "--config" => path = Some(PathBuf::from(value()?)),
                "--method" => method = Some(value()?),
                "--source" => source = Some(value()?),
                "--levels" if inline.is_none() => levels = true,
                "-h" | "--help" => {
                    println!("{HELP}");
                    return Ok(None);
                }
                "-v" | "--version" => {
                    println!("omni-cava {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                _ => return Err(format!("unknown argument {arg}; try --help")),
            }
        }
        let path = path.or_else(|| {
            config_dir().and_then(|dir| {
                ["omni-cava/config", "cava/config"]
                    .map(|p| dir.join(p))
                    .into_iter()
                    .find(|p| p.is_file())
            })
        });
        let mut cfg = Self::default();
        cfg.path = path.clone();
        if let Some(path) = path {
            let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            cfg.parse(&text, path.parent().unwrap_or(Path::new(".")), false)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        cfg.cli_method = method;
        cfg.cli_source = source;
        if let Some(m) = &cfg.cli_method {
            cfg.method = m.clone();
        }
        if let Some(s) = &cfg.cli_source {
            cfg.source = s.clone();
        }
        if !matches!(cfg.method.as_str(), "auto" | "pipewire" | "pulse" | "fifo") {
            return Err(format!(
                "unsupported input '{}': use pipewire, pulse or fifo",
                cfg.method
            ));
        }
        if cfg.method == "fifo" && cfg.source == "auto" {
            cfg.source = "/tmp/mpd.fifo".into();
        }
        if cfg.sample_rate == 0 {
            cfg.sample_rate = if cfg.method == "pipewire" { 48000 } else { 44100 };
        }
        cfg.validate()?;
        if cfg.source.is_empty() || cfg.source.contains('\0') {
            return Err("invalid source".into());
        }
        cfg.levels = levels;
        Ok(Some(cfg))
    }

    fn validate(&self) -> Result<(), String> {
        if !matches!(self.output.as_str(), "noncurses" | "ncurses" | "terminal" | "raw") {
            return Err(format!("unsupported output {}: use noncurses or raw", self.output));
        }
        if !matches!(self.data_format.as_str(), "binary" | "ascii") {
            return Err(format!("unsupported data_format {}: use binary or ascii", self.data_format));
        }
        if !matches!(self.bit_format, 8 | 16) {
            return Err("bit_format must be 8 or 16".into());
        }
        if self.ascii_range == 0 { return Err("ascii_max_range must be positive".into()); }
        if !matches!(self.sample_bits, 8 | 16 | 32) {
            return Err("sample_bits must be 8, 16 or 32".into());
        }
        Ok(())
    }
    pub fn reload(&self) -> Result<Self, String> {
        let mut cfg = Self::default();
        cfg.path = self.path.clone();
        cfg.levels = self.levels;
        cfg.cli_method = self.cli_method.clone();
        cfg.cli_source = self.cli_source.clone();
        if let Some(path) = &self.path {
            let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            cfg.parse(&text, path.parent().unwrap_or(Path::new(".")), false)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        if let Some(m) = &cfg.cli_method { cfg.method = m.clone(); }
        if let Some(s) = &cfg.cli_source { cfg.source = s.clone(); }
        if cfg.method == "fifo" && cfg.source == "auto" { cfg.source = "/tmp/mpd.fifo".into(); }
        if cfg.sample_rate == 0 {
            cfg.sample_rate = if cfg.method == "pipewire" { 48000 } else { 44100 };
        }
        cfg.validate()?;
        Ok(cfg)
    }
    fn parse(&mut self, text: &str, dir: &Path, is_theme: bool) -> Result<(), String> {
        let text = text.trim_start_matches('\u{feff}');
        let mut section = String::new();
        let mut mono = false;
        let mut mono_mode = Channels::Average;
        let mut grad = None;
        let mut horiz = false;
        let mut theme = None;
        let mut colors = [None; 8];
        let mut sides = [None; 8];
        let mut eq = BTreeMap::new();
        let v = &mut self.view;
        let s = &mut self.spectrum;
        for (line, raw) in text.lines().enumerate() {
            let raw = raw.trim();
            if raw.is_empty() || raw.starts_with([';', '#']) {
                continue;
            }
            if let Some(header) = raw.strip_prefix('[').and_then(|x| x.split_once(']')) {
                section = header.0.trim().to_ascii_lowercase();
                continue;
            }
            if is_theme && section != "color" {
                continue;
            }
            let Some((key, raw)) = raw.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let val = scalar(raw);
            let invalid = || format!("line {}: invalid {key} = {val}", line + 1);
            let num = |min: f32, max: f32| {
                val.parse::<f32>()
                    .ok()
                    .filter(|x| (min..=max).contains(x))
                    .ok_or_else(invalid)
            };
            let int = |min: usize, max: usize| {
                val.parse::<usize>()
                    .ok()
                    .filter(|x| (min..=max).contains(x))
                    .ok_or_else(invalid)
            };
            let boolean = || match val.to_ascii_lowercase().as_str() {
                "yes" | "true" | "on" | "1" => Ok(true),
                "no" | "false" | "off" | "0" => Ok(false),
                _ => Err(invalid()),
            };
            match (section.as_str(), key.as_str()) {
                ("general", "bars") => v.bars = int(0, 512)?,
                ("general", "bar_width") => v.width = int(1, 65535)?,
                ("general", "bar_spacing") => v.gap = int(0, 65535)?,
                ("general", "center_align") => v.center = boolean()?,
                ("general", "max_height") => v.max_height = int(1, 100)?,
                ("general", "framerate") => self.fps = int(0, 1000)?.max(1) as u32,
                ("general", "autosens") => s.autosens = num(0., 1000.)?,
                ("general", "sensitivity") => s.sensitivity = num(0., 1000000.)? / 100.,
                ("general", "lower_cutoff_freq") => s.low = num(0., 24000.)?.max(1.),
                ("general", "higher_cutoff_freq") => s.high = num(1., 24000.)?,
                ("general", "scaling") => s.decibel = val == "decibel",
                ("input", "method") => self.method = val.to_ascii_lowercase(),
                ("input", "source") => self.source = val.into(),
                ("input", "sample_rate") => self.sample_rate = int(1, 384000)? as u32,
                ("input", "sample_bits") => self.sample_bits = int(1, 64)? as u32,
                ("output", "method") => self.output = val.to_ascii_lowercase(),
                ("output", "orientation") => {
                    v.orientation = match val.to_ascii_lowercase().as_str() {
                        "bottom" => Orientation::Bottom,
                        "top" => Orientation::Top,
                        "left" => Orientation::Left,
                        "right" => Orientation::Right,
                        _ => return Err(format!("line {}: unsupported orientation {val}: use bottom, top, left or right", line + 1)),
                    }
                }
                ("output", "raw_target") => self.raw_target = val.into(),
                ("output", "data_format") => self.data_format = val.to_ascii_lowercase(),
                ("output", "bit_format") => {
                    self.bit_format = val.trim_end_matches("bit").parse().map_err(|_| invalid())?
                }
                ("output", "ascii_max_range") => self.ascii_range = int(0, 1000000)? as u32,
                ("output", "bar_delimiter") => self.bar_delim = int(0, 255)? as u8,
                ("output", "frame_delimiter") => self.frame_delim = int(0, 255)? as u8,
                ("output", "channels") => mono = val.eq_ignore_ascii_case("mono"),
                ("output", "mono_option") => {
                    mono_mode = match val {
                        "left" => Channels::Left,
                        "right" => Channels::Right,
                        _ => Channels::Average,
                    }
                }
                ("output", "reverse") => s.reverse = boolean()?,
                ("output", "show_idle_bar_heads") => v.idle_heads = boolean()?,
                ("output", "synchronized_sync") => v.sync = boolean()?,
                ("smoothing", "noise_reduction") => s.noise = num(0., 100.)? / 100.,
                ("smoothing", "monstercat") => s.spread = num(0., 1000.)?,
                ("smoothing", "waves") => s.waves = boolean()?,
                ("color", "background") => v.background = rgb(val)?,
                ("color", "foreground") => {
                    v.foreground = rgb(val)?;
                    grad.get_or_insert(false);
                }
                ("color", "gradient") => grad = Some(boolean()?),
                ("color", "horizontal_gradient") => horiz = boolean()?,
                ("color", "theme") if !is_theme && val != "none" => theme = Some(val),
                ("color", k) => {
                    let (palette, n) = if let Some(n) = k.strip_prefix("gradient_color_") {
                        (&mut colors, n)
                    } else if let Some(n) = k.strip_prefix("horizontal_gradient_color_") {
                        (&mut sides, n)
                    } else {
                        continue;
                    };
                    if let Ok(i @ 1..=8) = n.parse::<usize>() {
                        palette[i - 1] = rgb(val)?;
                    }
                }
                ("eq", k) => {
                    if let Ok(i) = k.parse::<usize>() {
                        eq.insert(i, num(0., 10000.)?);
                    }
                }
                _ => (),
            }
        }
        if s.low >= s.high {
            return Err("lower_cutoff_freq must be below higher_cutoff_freq".into());
        }
        if mono {
            s.channels = mono_mode;
        }
        if !eq.is_empty() {
            s.eq = eq.into_values().collect();
        }
        if grad == Some(false) || (grad.is_none() && horiz) {
            v.gradient.clear();
        } else if colors.iter().any(Option::is_some) {
            v.gradient = colors.into_iter().flatten().collect();
        }
        if horiz {
            v.horizontal = sides.into_iter().flatten().collect();
            if v.horizontal.is_empty() {
                v.horizontal = vec![[196, 81, 97], [242, 221, 225], [67, 66, 121]];
            }
        }
        if let Some(name) = theme {
            let relative = Path::new("themes").join(name);
            let local = dir.join(&relative);
            let path = if local.is_file() {
                local
            } else {
                config_dir().unwrap_or_default().join("cava").join(relative)
            };
            let data = match fs::read_to_string(&path) {
                Ok(data) => data,
                // The original ships these two themes built in and writes
                // them to the config dir on first run.
                Err(_) if name == "solarized_dark" => "[color]\nbackground = '#001e26'\nforeground = '#708183'\ngradient = 1\ngradient_color_1 = '#268bd2'\ngradient_color_2 = '#6c71c4'\ngradient_color_3 = '#cb4b16'\nhorizontal_gradient = 1\nhorizontal_gradient_color_1 = '#586e75'\nhorizontal_gradient_color_2 = '#b58900'\nhorizontal_gradient_color_3 = '#839496'\n".into(),
                Err(_) if name == "tricolor" => "[color]\nhorizontal_gradient = 1\nhorizontal_gradient_color_1 = '#c45161'\nhorizontal_gradient_color_2 = '#e094a0'\nhorizontal_gradient_color_3 = '#f2b6c0'\nhorizontal_gradient_color_4 = '#f2dde1'\nhorizontal_gradient_color_5 = '#cbc7d8'\nhorizontal_gradient_color_6 = '#8db7d2'\nhorizontal_gradient_color_7 = '#5e62a9'\nhorizontal_gradient_color_8 = '#434279'\n".into(),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            self.parse(&data, dir, true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rice_config_preserves_hex_and_source() {
        let mut c = Config::default();
        c.parse("[general]\nbars=32 ; stereo\nbar_spacing=0\n[input]\nmethod=pulse\nsource='Test.monitor'\n[output]\nmono_option=left\nchannels=mono\n[color]\ngradient=1\ngradient_color_2='#22ff00' ; note\ngradient_color_1=#aabbcc\n[smoothing]\nnoise_reduction=30\n",Path::new("."),false).unwrap();
        assert_eq!((c.view.bars, c.view.gap), (32, 0));
        assert_eq!(c.view.gradient, [[170, 187, 204], [34, 255, 0]]);
        assert_eq!(c.source, "Test.monitor");
        assert!(c.spectrum.channels == Channels::Left);
        assert_eq!(c.spectrum.noise, 0.3);
    }
    #[test]
    fn raw_fifo_orientation_keys_parse() {
        let mut c = Config::default();
        c.parse("[input]\nmethod=fifo\nsource=/tmp/mpd.fifo\nsample_bits=16\n[output]\nmethod=raw\norientation=left\nraw_target=/tmp/cava.fifo\ndata_format=ascii\nbit_format=8bit\nascii_max_range=100\nbar_delimiter=44\n", Path::new("."), false).unwrap();
        assert_eq!(c.method, "fifo");
        assert_eq!(c.output, "raw");
        assert_eq!(c.view.orientation, Orientation::Left);
        assert_eq!(c.raw_target, "/tmp/cava.fifo");
        assert_eq!((c.bit_format, c.ascii_range, c.bar_delim), (8, 100, b','));
        assert!(Config::default().parse("[output]\norientation=horizontal", Path::new("."), false).is_err());
    }
    #[test]
    fn bom_and_builtin_theme() {
        let mut c = Config::default();
        c.parse("\u{feff}[general]\nbars=8\n[color]\ntheme=solarized_dark\n", Path::new("/nonexistent"), false).unwrap();
        assert_eq!(c.view.bars, 8);
        assert_eq!(c.view.background, Some([0, 30, 38]));
        assert_eq!(c.view.gradient.len(), 3);
        let mut c = Config::default();
        c.parse("[color]\ntheme=tricolor\n", Path::new("/nonexistent"), false).unwrap();
        assert_eq!(c.view.horizontal.len(), 8);
    }
    #[test]
    fn reload_keeps_cli_overrides() {
        let path = std::env::temp_dir().join("omni-cava-reload-test.conf");
        fs::write(&path, "[input]\nmethod=fifo\nsource=/tmp/from-config.fifo\n").unwrap();
        let mut c = Config::default();
        c.path = Some(path.clone());
        c.cli_method = Some("fifo".into());
        c.cli_source = Some("/tmp/from-cli.fifo".into());
        c.method = "fifo".into();
        c.source = "/tmp/from-cli.fifo".into();
        let reloaded = c.reload().unwrap();
        assert_eq!(reloaded.source, "/tmp/from-cli.fifo");
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn reject_invalid_layout_and_nonfinite_gain() {
        for key in ["bar_width=0", "sensitivity=NaN", "lower_cutoff_freq=9000"] {
            assert!(
                Config::default()
                    .parse(&format!("[general]\n{key}"), Path::new("."), false)
                    .is_err()
            );
        }
    }
}
