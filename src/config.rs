use crate::{
    render::{Mode, Orientation, Rgb, View, palette},
    spectrum::{Channels, Spectrum, StereoLayout},
};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

const HELP: &str = "Usage: omni-cava [options]
  -p, --config PATH     Read a CAVA terminal config
  -h, --help            Show help
  -v, --version         Print version
      --method NAME     auto, pipewire, pulse, alsa, fifo, file or stdin
      --source NAME     auto (default output), auto_input, device name,
                        sink.monitor, fifo path or audio file path
      --mode NAME       bars, blocks, dots, wave, mirror or circle
      --palette NAME    classic, rainbow, sunset, ocean, neon, pastel,
                        matrix or mono
      --preset NAME     classic, neon, pastel, sunset, ocean, matrix or mono
      --stereo NAME     mirror, split or rows
      --peaks           Peak markers that hold, then fall
      --no-peaks        No peak markers
      --fps NUM         Frame rate limit, 1-240
      --bars NUM        Bar count, 0 fits the terminal
      --attack MS       Rise time constant
      --release MS      Fall time constant
      --noise-floor PCT Gate bars below this percent of full scale
      --sensitivity NUM Sensitivity multiplier, 1 is the config value
      --autogain        Automatic sensitivity
      --no-autogain     Fixed sensitivity
      --hot-reload      Reload the config when the file changes (default)
      --no-hot-reload   Reload only with the r key
      --levels          Log stereo frame count and raw peak (0..32768) to stderr
Boolean flags also accept =true and =false, e.g. --peaks=false.
Names for --method, --mode, --palette, --preset and --stereo ignore case.

Config: $XDG_CONFIG_HOME/{omni-cava,cava}/config (default: ~/.config).
Keys: Up/Down sensitivity, Left/Right bar count, r reload config, c reload colors,
      f/b cycle foreground/background, o orientation, m mode, p palette,
      s stereo layout, k peaks, q or Ctrl+C quit.";

pub struct Config {
    pub method: String,
    // A device name or a file/fifo path; paths need not be UTF-8.
    pub source: OsString,
    pub fps: u32,
    pub levels: bool,
    pub view: View,
    pub spectrum: Spectrum,
    pub path: Option<PathBuf>,
    pub output: String,
    pub raw_target: PathBuf,
    pub data_format: String,
    pub bit_format: u32,
    pub ascii_range: u32,
    pub bar_delim: u8,
    pub frame_delim: u8,
    pub sample_rate: u32,
    pub sample_bits: u32,
    pub hot_reload: bool,
    cli: Cli,
}

// Command line values that win over the config file, including after a
// hot reload.
#[derive(Clone, Default, Debug)]
struct Cli {
    method: Option<String>,
    source: Option<OsString>,
    preset: Option<String>,
    mode: Option<Mode>,
    palette: Option<String>,
    layout: Option<StereoLayout>,
    peaks: Option<bool>,
    fps: Option<u32>,
    bars: Option<usize>,
    attack: Option<f32>,
    release: Option<f32>,
    noise_floor: Option<f32>,
    sensitivity: Option<f32>,
    autogain: Option<bool>,
    hot_reload: Option<bool>,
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
            hot_reload: true,
            cli: Cli::default(),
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


fn take_value(
    flag: &str,
    inline: &mut Option<OsString>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<OsString, String> {
    inline
        .take()
        .or_else(|| args.next())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn take_text(
    flag: &str,
    inline: &mut Option<OsString>,
    args: &mut impl Iterator<Item = OsString>,
) -> Result<String, String> {
    take_value(flag, inline, args)?
        .into_string()
        .map_err(|v| format!("invalid UTF-8 value {} for {flag}", v.to_string_lossy()))
}

// Boolean flags take no value (--peaks) or =true/=false (--peaks=false).
// The --no- spelling negates, so --no-peaks=false turns peaks on.
fn take_bool(flag: &str, inline: &Option<OsString>, negated: bool) -> Result<bool, String> {
    let Some(value) = inline else {
        return Ok(!negated);
    };
    let value = value.to_string_lossy();
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(!negated),
        "false" | "0" | "no" | "off" => Ok(negated),
        _ => Err(format!(
            "invalid value {value} for {flag}: use true or false"
        )),
    }
}

fn no_value(flag: &str, inline: &Option<OsString>) -> Result<(), String> {
    if inline.is_some() {
        return Err(format!("{flag} does not take a value"));
    }
    Ok(())
}

fn int_value(flag: &str, value: String, min: i64, max: i64) -> Result<i64, String> {
    value
        .parse::<i64>()
        .ok()
        .filter(|x| (min..=max).contains(x))
        .ok_or_else(|| {
            format!("invalid value {value} for {flag}: expected a whole number in {min}..={max}")
        })
}

fn float_value(flag: &str, value: String, min: f32, max: f32) -> Result<f32, String> {
    value
        .parse::<f32>()
        .ok()
        .filter(|x| (min..=max).contains(x))
        .ok_or_else(|| format!("invalid value {value} for {flag}"))
}

// Returns None when --help or --version already printed and the program
// should exit. Paths and device names keep their original bytes; only
// keyword values are folded to lower case.
fn parse_args(
    args: Vec<OsString>,
) -> Result<Option<(Option<PathBuf>, Cli, bool)>, String> {
    let mut args = args.into_iter();
    let (mut path, mut cli, mut levels) = (None, Cli::default(), false);
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        let (flag_bytes, mut inline) = match bytes.iter().position(|&b| b == b'=') {
            Some(i) => (
                &bytes[..i],
                Some(OsString::from_vec(bytes[i + 1..].to_vec())),
            ),
            None => (bytes, None),
        };
        let flag = String::from_utf8_lossy(flag_bytes).into_owned();
        let flag = flag.as_str();
        match flag {
            "-p" | "--config" => path = Some(PathBuf::from(take_value(flag, &mut inline, &mut args)?)),
            "--method" => {
                cli.method = Some(take_text(flag, &mut inline, &mut args)?.to_ascii_lowercase())
            }
            "--source" => cli.source = Some(take_value(flag, &mut inline, &mut args)?),
            "--preset" => {
                let name = take_text(flag, &mut inline, &mut args)?.to_ascii_lowercase();
                Config::default().apply_preset(&name)?;
                cli.preset = Some(name);
            }
            "--mode" => {
                let name = take_text(flag, &mut inline, &mut args)?.to_ascii_lowercase();
                cli.mode =
                    Some(Mode::parse(&name).ok_or_else(|| format!("unknown mode {name}"))?);
            }
            "--palette" => {
                let name = take_text(flag, &mut inline, &mut args)?.to_ascii_lowercase();
                if palette(&name).is_none() {
                    return Err(format!("unknown palette {name}"));
                }
                cli.palette = Some(name);
            }
            "--stereo" => {
                let name = take_text(flag, &mut inline, &mut args)?.to_ascii_lowercase();
                cli.layout = Some(
                    StereoLayout::parse(&name)
                        .ok_or_else(|| format!("unknown stereo layout {name}"))?,
                );
            }
            "--peaks" => cli.peaks = Some(take_bool(flag, &inline, false)?),
            "--no-peaks" => cli.peaks = Some(take_bool(flag, &inline, true)?),
            "--autogain" => cli.autogain = Some(take_bool(flag, &inline, false)?),
            "--no-autogain" => cli.autogain = Some(take_bool(flag, &inline, true)?),
            "--hot-reload" => cli.hot_reload = Some(take_bool(flag, &inline, false)?),
            "--no-hot-reload" => cli.hot_reload = Some(take_bool(flag, &inline, true)?),
            "--fps" => {
                cli.fps = Some(int_value(flag, take_text(flag, &mut inline, &mut args)?, 1, 240)? as u32)
            }
            "--bars" => {
                cli.bars = Some(int_value(flag, take_text(flag, &mut inline, &mut args)?, 0, 512)? as usize)
            }
            "--attack" => {
                cli.attack = Some(float_value(flag, take_text(flag, &mut inline, &mut args)?, 0., 10000.)? / 1000.)
            }
            "--release" => {
                cli.release = Some(float_value(flag, take_text(flag, &mut inline, &mut args)?, 0., 10000.)? / 1000.)
            }
            "--noise-floor" => {
                cli.noise_floor = Some(float_value(flag, take_text(flag, &mut inline, &mut args)?, 0., 100.)? / 100.)
            }
            "--sensitivity" => {
                cli.sensitivity = Some(float_value(flag, take_text(flag, &mut inline, &mut args)?, 0., 1000.)?)
            }
            "--levels" => {
                no_value(flag, &inline)?;
                levels = true;
            }
            "-h" | "--help" => {
                no_value(flag, &inline)?;
                println!("{HELP}");
                return Ok(None);
            }
            "-v" | "--version" => {
                no_value(flag, &inline)?;
                println!("omni-cava {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            _ => return Err(format!("unknown argument {}; try --help", arg.to_string_lossy())),
        }
    }
    Ok(Some((path, cli, levels)))
}

// Real CAVA keys this program does not implement. They get an honest
// "unsupported" error instead of being silently ignored, so a config
// copied from CAVA does not quietly lose behaviour.
const UNSUPPORTED_KEYS: &[(&str, &str)] = &[
    ("general", "sleep_timer"),
    ("output", "x_axis_scale"),
    ("color", "gradient_count"),
    ("color", "horizontal_gradient_count"),
    ("smoothing", "integral"),
];

fn unknown_key(section: &str, key: &str, line: usize) -> String {
    if UNSUPPORTED_KEYS.contains(&(section, key)) {
        format!("line {line}: unsupported cava key [{section}] {key}")
    } else {
        format!("line {line}: unknown key [{section}] {key}")
    }
}

// A theme name is a plain file name under themes/: no separators, no
// parent references, nothing that needs quoting in a path.
fn valid_theme_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl Config {
    // A preset sets mode, palette and motion together; explicit config
    // keys and command line options still win over it.
    pub fn apply_preset(&mut self, name: &str) -> Result<(), String> {
        let (mode, pal, peaks, fps) = match name.to_ascii_lowercase().as_str() {
            "classic" => (Mode::Bars, "classic", false, 60),
            "neon" => (Mode::Mirror, "neon", true, 60),
            "pastel" => (Mode::Dots, "pastel", false, 45),
            "sunset" => (Mode::Wave, "sunset", false, 50),
            "ocean" => (Mode::Circle, "ocean", true, 45),
            "matrix" => (Mode::Blocks, "matrix", false, 55),
            "mono" => (Mode::Bars, "mono", true, 40),
            _ => return Err(format!("unknown preset {name}")),
        };
        self.view.mode = mode;
        self.view.gradient = palette(pal).unwrap();
        self.view.peaks = peaks;
        self.fps = fps;
        Ok(())
    }

    fn apply_cli(&mut self) {
        let cli = self.cli.clone();
        if let Some(preset) = &cli.preset {
            let _ = self.apply_preset(preset);
        }
        if let Some(m) = &cli.method {
            self.method = m.clone();
        }
        if let Some(s) = &cli.source {
            self.source = s.clone();
        }
        if let Some(mode) = cli.mode {
            self.view.mode = mode;
        }
        if let Some(name) = &cli.palette {
            if let Some(stops) = palette(name) {
                self.view.gradient = stops;
            }
        }
        if let Some(layout) = cli.layout {
            self.view.layout = layout;
            self.spectrum.layout = layout;
        }
        if let Some(peaks) = cli.peaks {
            self.view.peaks = peaks;
        }
        if let Some(fps) = cli.fps {
            self.fps = fps;
        }
        if let Some(bars) = cli.bars {
            self.view.bars = bars;
        }
        if let Some(attack) = cli.attack {
            self.spectrum.attack = attack;
        }
        if let Some(release) = cli.release {
            self.spectrum.release = release;
        }
        if let Some(floor) = cli.noise_floor {
            self.spectrum.noise_floor = floor;
        }
        if let Some(sensitivity) = cli.sensitivity {
            self.spectrum.sensitivity *= sensitivity;
        }
        if let Some(autogain) = cli.autogain {
            self.spectrum.autogain = autogain;
        }
        if let Some(hot) = cli.hot_reload {
            self.hot_reload = hot;
        }
    }

    // True when --no-hot-reload was given: hot reload stays off even if
    // the config file turns it on.
    pub fn hot_reload_forced_off(&self) -> bool {
        self.cli.hot_reload == Some(false)
    }

    // Best-effort look at the file's hot_reload key, for when the file
    // does not parse: an edit that turns hot reload on and breaks
    // something else should still report the breakage. A value that
    // is neither true nor false counts as an attempt to change it.
    pub fn file_hot_reload_hint(&self) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let Ok(text) = fs::read_to_string(path) else {
            return false;
        };
        let mut section = "";
        let mut hint = false;
        for raw in text.lines() {
            let raw = raw.trim();
            if let Some(header) = raw.strip_prefix('[').and_then(|x| x.split_once(']')) {
                section = if header.0.trim().eq_ignore_ascii_case("general") {
                    "general"
                } else {
                    ""
                };
                continue;
            }
            if section == "general" {
                if let Some((key, value)) = raw.split_once('=') {
                    if key.trim().eq_ignore_ascii_case("hot_reload") {
                        hint = !matches!(
                            scalar(value).to_ascii_lowercase().as_str(),
                            "no" | "false" | "off" | "0"
                        );
                    }
                }
            }
        }
        hint
    }

    pub fn source_is(&self, name: &str) -> bool {
        self.source.as_bytes() == name.as_bytes()
    }

    pub fn cli() -> Result<Option<Self>, String> {
        let Some((path, cli, levels)) = parse_args(env::args_os().skip(1).collect())? else {
            return Ok(None);
        };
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
        cfg.cli = cli;
        cfg.apply_cli();
        cfg.finish()?;
        cfg.levels = levels;
        Ok(Some(cfg))
    }

    fn finish(&mut self) -> Result<(), String> {
        if !matches!(
            self.method.as_str(),
            "auto" | "pipewire" | "pulse" | "alsa" | "fifo" | "file" | "stdin"
        ) {
            return Err(format!(
                "unsupported input '{}': use pipewire, pulse, alsa, fifo, file or stdin",
                self.method
            ));
        }
        if self.method == "fifo" && self.source_is("auto") {
            self.source = "/tmp/mpd.fifo".into();
        }
        if self.method == "file" && (self.source_is("auto") || self.source_is("auto_input")) {
            return Err("file input needs --source PATH".into());
        }
        if self.sample_rate == 0 {
            self.sample_rate = match self.method.as_str() {
                "pulse" | "fifo" => 44100,
                _ => 48000,
            };
        }
        self.validate()?;
        if self.source.is_empty() || self.source.as_bytes().contains(&0) {
            return Err("invalid source".into());
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.output.as_str(),
            "noncurses" | "ncurses" | "terminal" | "raw"
        ) {
            return Err(format!(
                "unsupported output {}: use noncurses or raw",
                self.output
            ));
        }
        if !matches!(self.data_format.as_str(), "binary" | "ascii") {
            return Err(format!(
                "unsupported data_format {}: use binary or ascii",
                self.data_format
            ));
        }
        if !matches!(self.bit_format, 8 | 16) {
            return Err("bit_format must be 8 or 16".into());
        }
        if self.ascii_range == 0 {
            return Err("ascii_max_range must be positive".into());
        }
        if !matches!(self.sample_bits, 8 | 16 | 24 | 32) {
            return Err("sample_bits must be 8, 16, 24 or 32".into());
        }
        if self.sample_rate != 0 && !crate::audio::SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(format!(
                "sample_rate must be in {}..={}",
                crate::audio::SAMPLE_RATES.start(),
                crate::audio::SAMPLE_RATES.end()
            ));
        }
        Ok(())
    }
    pub fn reload(&self) -> Result<Self, String> {
        let mut cfg = Self::default();
        cfg.path = self.path.clone();
        cfg.levels = self.levels;
        cfg.cli = self.cli.clone();
        if let Some(path) = &self.path {
            let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            cfg.parse(&text, path.parent().unwrap_or(Path::new(".")), false)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        cfg.apply_cli();
        cfg.finish()?;
        Ok(cfg)
    }
    fn parse(&mut self, text: &str, dir: &Path, is_theme: bool) -> Result<(), String> {
        let text = text.trim_start_matches('\u{feff}');
        // A preset is the base layer: apply it first, then let explicit
        // keys in the file override it wherever they appear.
        if !is_theme {
            let mut section = "";
            for (line, raw) in text.lines().enumerate() {
                let raw = raw.trim();
                if let Some(header) = raw.strip_prefix('[').and_then(|x| x.split_once(']')) {
                    section = match header.0.trim().to_ascii_lowercase().as_str() {
                        "general" => "general",
                        _ => "",
                    };
                    continue;
                }
                if section == "general" {
                    if let Some((key, value)) = raw.split_once('=') {
                        if key.trim().eq_ignore_ascii_case("preset") {
                            self.apply_preset(scalar(value))
                                .map_err(|e| format!("line {}: {e}", line + 1))?;
                        }
                    }
                }
            }
        }
        let mut section = String::new();
        let mut mono = false;
        let mut mono_mode = Channels::Average;
        let mut grad = None;
        let mut horiz = false;
        let mut palette_name = None;
        let mut theme = None;
        let mut colors = [None; 8];
        let mut sides = [None; 8];
        let mut eq = BTreeMap::new();
        let mut hot_reload = self.hot_reload;
        let v = &mut self.view;
        let s = &mut self.spectrum;
        for (line, raw) in text.lines().enumerate() {
            let raw = raw.trim();
            if raw.is_empty() || raw.starts_with([';', '#']) {
                continue;
            }
            if raw.starts_with('[') {
                let Some((name, rest)) = raw[1..].split_once(']') else {
                    return Err(format!("line {}: malformed section header {raw}", line + 1));
                };
                let rest = rest.trim();
                if !rest.is_empty() && !rest.starts_with([';', '#']) {
                    return Err(format!("line {}: malformed section header {raw}", line + 1));
                }
                section = name.trim().to_ascii_lowercase();
                if !matches!(
                    section.as_str(),
                    "general" | "input" | "output" | "color" | "smoothing" | "eq"
                ) {
                    return Err(format!("line {}: unknown section [{section}]", line + 1));
                }
                if is_theme && section != "color" {
                    return Err(format!(
                        "line {}: theme files may only contain [color], not [{section}]",
                        line + 1
                    ));
                }
                continue;
            }
            if section.is_empty() {
                return Err(format!(
                    "line {}: key outside a section: {raw}",
                    line + 1
                ));
            }
            let Some((key, raw)) = raw.split_once('=') else {
                return Err(format!(
                    "line {}: expected key = value, got {raw}",
                    line + 1
                ));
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
                ("general", "framerate") | ("general", "fps") => {
                    self.fps = int(0, 240)?.max(1) as u32
                }
                ("general", "preset") => {}
                ("general", "hot_reload") => hot_reload = boolean()?,
                ("general", "autosens") => s.autosens = num(0., 1000.)?,
                ("general", "sensitivity") => s.sensitivity = num(0., 1000000.)? / 100.,
                ("general", "lower_cutoff_freq") => s.low = num(0., 24000.)?.max(1.),
                ("general", "higher_cutoff_freq") => s.high = num(1., 24000.)?,
                ("general", "scaling") => {
                    s.decibel = match val.to_ascii_lowercase().as_str() {
                        "decibel" => true,
                        "linear" => false,
                        _ => return Err(invalid()),
                    }
                }
                ("input", "method") => self.method = val.to_ascii_lowercase(),
                ("input", "source") => self.source = val.into(),
                ("input", "sample_rate") => {
                    self.sample_rate = int(
                        *crate::audio::SAMPLE_RATES.start() as usize,
                        *crate::audio::SAMPLE_RATES.end() as usize,
                    )? as u32
                }
                ("input", "sample_bits") => {
                    let bits = int(1, 64)?;
                    if !matches!(bits, 8 | 16 | 24 | 32) {
                        return Err(format!(
                            "line {}: sample_bits must be 8, 16, 24 or 32",
                            line + 1
                        ));
                    }
                    self.sample_bits = bits as u32;
                }
                ("output", "method") => self.output = val.to_ascii_lowercase(),
                ("output", "orientation") => {
                    v.orientation = match val.to_ascii_lowercase().as_str() {
                        "bottom" => Orientation::Bottom,
                        "top" => Orientation::Top,
                        "left" => Orientation::Left,
                        "right" => Orientation::Right,
                        _ => {
                            return Err(format!(
                                "line {}: unsupported orientation {val}: use bottom, top, left or right",
                                line + 1
                            ));
                        }
                    }
                }
                ("output", "raw_target") => self.raw_target = val.into(),
                ("output", "data_format") => self.data_format = val.to_ascii_lowercase(),
                ("output", "bit_format") => {
                    let lower = val.to_ascii_lowercase();
                    let digits = lower.trim_end_matches("bit").trim_end_matches('-');
                    self.bit_format = digits.parse().map_err(|_| invalid())?;
                }
                ("output", "ascii_max_range") => self.ascii_range = int(0, 1000000)? as u32,
                ("output", "bar_delimiter") => self.bar_delim = int(0, 255)? as u8,
                ("output", "frame_delimiter") => self.frame_delim = int(0, 255)? as u8,
                ("output", "channels") => {
                    mono = match val.to_ascii_lowercase().as_str() {
                        "mono" => true,
                        "stereo" => false,
                        _ => return Err(invalid()),
                    }
                }
                ("output", "mono_option") => {
                    mono_mode = match val.to_ascii_lowercase().as_str() {
                        "left" => Channels::Left,
                        "right" => Channels::Right,
                        "average" => Channels::Average,
                        _ => return Err(invalid()),
                    }
                }
                ("output", "reverse") => s.reverse = boolean()?,
                ("output", "mode") => {
                    v.mode = Mode::parse(&val.to_ascii_lowercase())
                        .ok_or_else(|| format!("line {}: unknown mode {val}", line + 1))?
                }
                ("output", "stereo_layout") | ("output", "layout") => {
                    let layout = StereoLayout::parse(&val.to_ascii_lowercase())
                        .ok_or_else(|| format!("line {}: unknown stereo layout {val}", line + 1))?;
                    v.layout = layout;
                    s.layout = layout;
                }
                ("output", "peaks") => v.peaks = boolean()?,
                ("output", "peak_hold") => v.peak_hold = num(0., 10000.)? / 1000.,
                ("output", "peak_fall") => v.peak_fall = num(0., 100.)?,
                ("output", "show_idle_bar_heads") => v.idle_heads = boolean()?,
                ("output", "synchronized_sync") => v.sync = boolean()?,
                ("smoothing", "noise_reduction") => s.noise = num(0., 100.)? / 100.,
                ("smoothing", "monstercat") => s.spread = num(0., 1000.)?,
                ("smoothing", "waves") => s.waves = boolean()?,
                ("smoothing", "attack") => s.attack = num(0., 10000.)? / 1000.,
                ("smoothing", "release") => s.release = num(0., 10000.)? / 1000.,
                ("smoothing", "noise_floor") => s.noise_floor = num(0., 100.)? / 100.,
                ("smoothing", "autogain") => s.autogain = boolean()?,
                ("color", "background") => {
                    v.background = rgb(val).map_err(|e| format!("line {}: {e}", line + 1))?
                }
                ("color", "foreground") => {
                    v.foreground = rgb(val).map_err(|e| format!("line {}: {e}", line + 1))?;
                    grad.get_or_insert(false);
                }
                ("color", "gradient") => grad = Some(boolean()?),
                ("color", "horizontal_gradient") => horiz = boolean()?,
                ("color", "theme") if !is_theme => {
                    if !val.eq_ignore_ascii_case("none") {
                        if !valid_theme_name(val) {
                            return Err(format!(
                                "line {}: invalid theme name {val}: use letters, digits, '.', '_' or '-' without path separators",
                                line + 1
                            ));
                        }
                        theme = Some(val);
                    }
                }
                ("color", "palette") => {
                    if palette(&val.to_ascii_lowercase()).is_none() {
                        return Err(format!("line {}: unknown palette {val}", line + 1));
                    }
                    palette_name = Some(val.to_ascii_lowercase());
                }
                ("color", k) => {
                    let (palette, n) = if let Some(n) = k.strip_prefix("gradient_color_") {
                        (&mut colors, n)
                    } else if let Some(n) = k.strip_prefix("horizontal_gradient_color_") {
                        (&mut sides, n)
                    } else {
                        return Err(unknown_key(&section, k, line + 1));
                    };
                    match n.parse::<usize>() {
                        Ok(i @ 1..=8) => {
                            palette[i - 1] =
                                rgb(val).map_err(|e| format!("line {}: {e}", line + 1))?;
                        }
                        _ => {
                            return Err(format!(
                                "line {}: {k} is out of range: gradient colors are numbered 1 to 8",
                                line + 1
                            ));
                        }
                    }
                }
                ("eq", k) => match k.parse::<usize>() {
                    Ok(i @ 1..) => {
                        eq.insert(i, num(0., 10000.)?);
                    }
                    _ => return Err(unknown_key(&section, k, line + 1)),
                },
                _ => return Err(unknown_key(&section, &key, line + 1)),
            }
        }
        self.hot_reload = hot_reload;
        if s.low >= s.high {
            return Err("lower_cutoff_freq must be below higher_cutoff_freq".into());
        }
        if mono {
            s.channels = mono_mode;
        }
        if !eq.is_empty() {
            s.eq = eq.into_values().collect();
        }
        if grad == Some(false) || (grad.is_none() && horiz && palette_name.is_none()) {
            v.gradient.clear();
        } else if colors.iter().any(Option::is_some) {
            v.gradient = colors.into_iter().flatten().collect();
        } else if let Some(name) = &palette_name {
            v.gradient = palette(name).unwrap();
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
        assert_eq!(c.raw_target, Path::new("/tmp/cava.fifo"));
        assert_eq!((c.bit_format, c.ascii_range, c.bar_delim), (8, 100, b','));
        assert!(
            Config::default()
                .parse("[output]\norientation=horizontal", Path::new("."), false)
                .is_err()
        );
    }
    #[test]
    fn bom_and_builtin_theme() {
        let mut c = Config::default();
        c.parse(
            "\u{feff}[general]\nbars=8\n[color]\ntheme=solarized_dark\n",
            Path::new("/nonexistent"),
            false,
        )
        .unwrap();
        assert_eq!(c.view.bars, 8);
        assert_eq!(c.view.background, Some([0, 30, 38]));
        assert_eq!(c.view.gradient.len(), 3);
        let mut c = Config::default();
        c.parse(
            "[color]\ntheme=tricolor\n",
            Path::new("/nonexistent"),
            false,
        )
        .unwrap();
        assert_eq!(c.view.horizontal.len(), 8);
    }
    #[test]
    fn reload_keeps_cli_overrides() {
        let path = std::env::temp_dir().join("omni-cava-reload-test.conf");
        fs::write(
            &path,
            "[input]\nmethod=fifo\nsource=/tmp/from-config.fifo\n",
        )
        .unwrap();
        let mut c = Config::default();
        c.path = Some(path.clone());
        c.cli.method = Some("fifo".into());
        c.cli.source = Some("/tmp/from-cli.fifo".into());
        c.method = "fifo".into();
        c.source = "/tmp/from-cli.fifo".into();
        let reloaded = c.reload().unwrap();
        assert_eq!(reloaded.source, "/tmp/from-cli.fifo");
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn preset_palette_mode_and_smoothing_keys() {
        let mut c = Config::default();
        c.parse("[general]\npreset=neon\nfps=30\n[output]\nmode=dots\nstereo_layout=rows\npeaks=1\npeak_hold=250\n[color]\npalette=ocean\n[smoothing]\nattack=10\nrelease=200\nnoise_floor=5\nautogain=0\n", Path::new("."), false).unwrap();
        // Explicit keys win over the preset, wherever they appear.
        assert_eq!(c.view.mode, Mode::Dots);
        assert_eq!(c.fps, 30);
        assert_eq!(c.view.gradient, palette("ocean").unwrap());
        assert!(c.view.peaks && c.view.peak_hold == 0.25);
        assert!(c.view.layout == StereoLayout::Rows && c.spectrum.layout == StereoLayout::Rows);
        assert_eq!((c.spectrum.attack, c.spectrum.release), (0.01, 0.2));
        assert_eq!(c.spectrum.noise_floor, 0.05);
        assert!(!c.spectrum.autogain);
        assert!(
            Config::default()
                .parse("[general]\npreset=nope", Path::new("."), false)
                .is_err()
        );
        assert!(
            Config::default()
                .parse("[output]\nmode=nope", Path::new("."), false)
                .is_err()
        );
        assert!(
            Config::default()
                .parse("[color]\npalette=nope", Path::new("."), false)
                .is_err()
        );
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
    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_booleans_case_and_whole_numbers() {
        let (_, cli, _) = parse_args(args(&["--peaks=false"])).unwrap().unwrap();
        assert_eq!(cli.peaks, Some(false));
        let (_, cli, _) = parse_args(args(&["--no-peaks=false"])).unwrap().unwrap();
        assert_eq!(cli.peaks, Some(true));
        let (_, cli, _) = parse_args(args(&["--autogain=true", "--hot-reload=false"]))
            .unwrap()
            .unwrap();
        assert_eq!((cli.autogain, cli.hot_reload), (Some(true), Some(false)));
        assert!(parse_args(args(&["--peaks=maybe"])).is_err());
        // Keyword values ignore case, like the config file.
        let (_, cli, _) = parse_args(args(&[
            "--method",
            "FILE",
            "--mode",
            "Circle",
            "--palette",
            "NEON",
            "--preset",
            "Neon",
            "--stereo",
            "ROWS",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(cli.method.as_deref(), Some("file"));
        assert_eq!(cli.mode, Some(Mode::Circle));
        assert_eq!(cli.palette.as_deref(), Some("neon"));
        assert_eq!(cli.preset.as_deref(), Some("neon"));
        assert_eq!(cli.layout, Some(StereoLayout::Rows));
        // Flags without a value reject one.
        for flag in ["--help=x", "--version=1", "--levels=yes", "-h=x"] {
            let error = parse_args(args(&[flag])).unwrap_err();
            assert!(error.contains("does not take a value"), "{flag}: {error}");
        }
        // Whole-number options reject fractions instead of truncating.
        for flag in ["--fps=60.9", "--bars=12.5", "--fps", "--fps=0", "--bars=-1"] {
            assert!(parse_args(args(&[flag])).is_err(), "{flag}");
        }
        let (_, cli, _) = parse_args(args(&["--fps=60", "--bars", "32"]))
            .unwrap()
            .unwrap();
        assert_eq!((cli.fps, cli.bars), (Some(60), Some(32)));
    }

    #[test]
    fn cli_non_utf8_paths_survive() {
        let config = OsString::from_vec(b"/tmp/omni-cava-\xff.conf".to_vec());
        let source = OsString::from_vec(b"/tmp/omni-cava-\xff.wav".to_vec());
        let (path, cli, _) = parse_args(vec![
            OsString::from("--config"),
            config.clone(),
            OsString::from("--source"),
            source.clone(),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(path, Some(PathBuf::from(config)));
        assert_eq!(cli.source, Some(source));
    }

    #[test]
    fn config_unknown_keys_are_errors_with_lines() {
        for (text, want) in [
            ("[general]\nbogus_key=1\n", "line 2: unknown key [general] bogus_key"),
            ("[bogus]\nbars=8\n", "line 1: unknown section [bogus]"),
            ("[general]\nbars 8\n", "line 2: expected key = value"),
            ("bars=8\n", "line 1: key outside a section"),
            (
                "[general]\nsleep_timer=5\n",
                "line 2: unsupported cava key [general] sleep_timer",
            ),
            (
                "[smoothing]\nintegral=77\n",
                "unsupported cava key [smoothing] integral",
            ),
            ("[color]\ngradient_color_9='#ffffff'\n", "out of range"),
            ("[eq]\nbass=2\n", "unknown key [eq] bass"),
        ] {
            let error = Config::default()
                .parse(text, Path::new("."), false)
                .unwrap_err();
            assert!(error.contains(want), "{text:?}: {error}");
        }
    }

    #[test]
    fn config_case_24bit_and_sample_rate_range() {
        let mut c = Config::default();
        c.parse(
            "[general]\nscaling=DECIBEL\n[input]\nmethod=FIFO\nsample_rate=44100\nsample_bits=24\n[output]\nchannels=MONO\nmono_option=LEFT\n",
            Path::new("."),
            false,
        )
        .unwrap();
        assert!(c.spectrum.decibel);
        assert_eq!((c.method.as_str(), c.sample_bits), ("fifo", 24));
        assert!(c.spectrum.channels == Channels::Left);
        for text in [
            "[input]\nsample_rate=1\n",
            "[input]\nsample_rate=999999\n",
            "[input]\nsample_bits=12\n",
            "[general]\nscaling=loud\n",
            "[output]\nchannels=surround\n",
            "[output]\nmono_option=middle\n",
        ] {
            assert!(
                Config::default().parse(text, Path::new("."), false).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn theme_name_cannot_escape_themes_dir() {
        for name in ["../../etc/passwd", "../secret", "a/b", "..", ".hidden", "a b"] {
            let error = Config::default()
                .parse(&format!("[color]\ntheme={name}\n"), Path::new("."), false)
                .unwrap_err();
            assert!(error.contains("invalid theme name"), "{name}: {error}");
        }
        // A safe name passes validation and only fails on the missing file.
        let error = Config::default()
            .parse("[color]\ntheme=my-theme_1\n", Path::new("/nonexistent"), false)
            .unwrap_err();
        assert!(!error.contains("invalid theme name"), "{error}");
    }

    #[test]
    fn hot_reload_zero_to_one_and_cli_pin() {
        let path = std::env::temp_dir().join(format!(
            "omni-cava-hot-reload-test-{}.conf",
            std::process::id()
        ));
        fs::write(&path, "[general]\nhot_reload=0\nbars=8\n").unwrap();
        let mut c = Config::default();
        c.path = Some(path.clone());
        c.parse("[general]\nhot_reload=0\nbars=8\n", Path::new("."), false)
            .unwrap();
        assert!(!c.hot_reload);
        // Editing 0 -> 1 must be visible to the reload decision.
        fs::write(&path, "[general]\nhot_reload=1\nbars=16\n").unwrap();
        let reloaded = c.reload().unwrap();
        assert!(reloaded.hot_reload && reloaded.view.bars == 16);
        // --no-hot-reload pins it off whatever the file says.
        c.cli.hot_reload = Some(false);
        assert!(c.hot_reload_forced_off());
        let reloaded = c.reload().unwrap();
        assert!(!reloaded.hot_reload);
        fs::remove_file(path).unwrap();
    }
}
