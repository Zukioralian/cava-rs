use crate::spectrum::StereoLayout;
use std::fmt::Write;

pub type Rgb = [u8; 3];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Orientation {
    Bottom,
    Top,
    Left,
    Right,
}
impl Orientation {
    pub fn next(self) -> Self {
        match self {
            Self::Bottom => Self::Right,
            Self::Right => Self::Top,
            Self::Top => Self::Left,
            Self::Left => Self::Bottom,
        }
    }
    pub fn horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Bars,
    Blocks,
    Dots,
    Wave,
    Mirror,
    Circle,
}
impl Mode {
    pub fn next(self) -> Self {
        match self {
            Self::Bars => Self::Blocks,
            Self::Blocks => Self::Dots,
            Self::Dots => Self::Wave,
            Self::Wave => Self::Mirror,
            Self::Mirror => Self::Circle,
            Self::Circle => Self::Bars,
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "bars" => Some(Self::Bars),
            "blocks" => Some(Self::Blocks),
            "dots" => Some(Self::Dots),
            "wave" => Some(Self::Wave),
            "mirror" => Some(Self::Mirror),
            "circle" => Some(Self::Circle),
            _ => None,
        }
    }
}

// Named truecolor palettes, same names as omni-pipes. The gradient runs
// along bar height, first stop at the base.
pub fn palette(name: &str) -> Option<Vec<Rgb>> {
    let stops: &[[u8; 3]] = match name {
        "classic" => &[[89, 204, 51], [204, 204, 51], [204, 51, 51]],
        "rainbow" => &[
            [255, 0, 0],
            [255, 165, 0],
            [255, 255, 0],
            [0, 200, 0],
            [0, 120, 255],
            [140, 0, 255],
        ],
        "sunset" => &[[255, 94, 58], [255, 149, 0], [255, 45, 120], [120, 40, 180]],
        "ocean" => &[[0, 90, 160], [0, 180, 200], [80, 255, 210], [0, 120, 255]],
        "neon" => &[[57, 255, 20], [0, 255, 255], [255, 0, 255], [255, 255, 0]],
        "pastel" => &[
            [255, 183, 197],
            [255, 223, 186],
            [186, 255, 201],
            [186, 225, 255],
            [220, 186, 255],
        ],
        "matrix" => &[[0, 60, 0], [0, 180, 60], [140, 255, 170]],
        "mono" => &[[70, 70, 70], [200, 200, 200], [255, 255, 255]],
        _ => return None,
    };
    Some(stops.to_vec())
}
pub const PALETTES: [&str; 8] = [
    "classic", "rainbow", "sunset", "ocean", "neon", "pastel", "matrix", "mono",
];

#[derive(Clone)]
pub struct View {
    pub bars: usize,
    pub width: usize,
    pub gap: usize,
    pub center: bool,
    pub max_height: usize,
    pub idle_heads: bool,
    pub background: Option<Rgb>,
    pub foreground: Option<Rgb>,
    pub gradient: Vec<Rgb>,
    pub horizontal: Vec<Rgb>,
    pub sync: bool,
    pub orientation: Orientation,
    pub mode: Mode,
    pub layout: StereoLayout,
    pub peaks: bool,
    // Seconds a peak marker holds before it starts falling, and the
    // fall speed in full-scale heights per second.
    pub peak_hold: f32,
    pub peak_fall: f32,
}
impl Default for View {
    fn default() -> Self {
        Self {
            bars: 0,
            width: 2,
            gap: 1,
            center: true,
            max_height: 100,
            idle_heads: true,
            background: None,
            foreground: None,
            gradient: palette("classic").unwrap(),
            horizontal: vec![],
            sync: false,
            orientation: Orientation::Bottom,
            mode: Mode::Bars,
            layout: StereoLayout::Mirror,
            peaks: false,
            peak_hold: 0.5,
            peak_fall: 0.5,
        }
    }
}

fn gradient(stops: &[Rgb], t: f32) -> Option<Rgb> {
    let last = stops.len().checked_sub(1)?;
    let t = t.clamp(0., 1.) * last as f32;
    let a = t as usize;
    Some(blend(stops[a], stops[(a + 1).min(last)], t.fract()))
}
fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 * (1. - t) + b[i] as f32 * t).round() as u8)
}

// Index of the named palette whose stops equal `gradient`, if any.
// Lets the palette key continue from the palette actually in use
// (config/preset) instead of restarting from the first one; a custom
// gradient matches nothing and returns None.
pub fn palette_index(gradient: &[Rgb]) -> Option<usize> {
    PALETTES
        .iter()
        .position(|name| palette(name).as_deref() == Some(gradient))
}

// Cells a bar may use out of `span` under max_height percent. At
// least one cell whenever there is any room, matching the plain bar
// behaviour for tiny percentages.
fn extent(span: usize, max_height: usize) -> usize {
    if span == 0 {
        0
    } else {
        (span * max_height.min(100) / 100).max(1).min(span)
    }
}

// Round a centre-relative offset to a cell coordinate so opposite
// offsets land in mirror cells: round(centre + d) with ties toward
// the centre. Plain rounding puts both horizontal tips of a circle
// one cell further right than their mirror images when the centre
// sits between cells.
fn symmetric_round(centre: f32, d: f32) -> isize {
    if d.abs() < 1e-6 {
        return centre.floor() as isize;
    }
    let frac = centre.fract();
    let q = (d.abs() - frac - 0.5).ceil() + frac;
    (centre + d.signum() * q) as isize
}

// Resample a per-bar vector to a new count by linear interpolation
// over bar position (used for peak markers on resize/key presses).
fn resample(old: &[f32], count: usize) -> Vec<f32> {
    if count == 0 {
        return Vec::new();
    }
    if old.is_empty() {
        return vec![0.; count];
    }
    if old.len() == 1 {
        return vec![old[0]; count];
    }
    if count == 1 {
        return vec![old[old.len() / 2]];
    }
    (0..count)
        .map(|i| {
            let pos = i as f32 * (old.len() - 1) as f32 / (count - 1) as f32;
            let lo = pos as usize;
            let hi = (lo + 1).min(old.len() - 1);
            old[lo] * (1. - pos.fract()) + old[hi] * pos.fract()
        })
        .collect()
}

type Cell = (char, Option<Rgb>);
const BLANK: Cell = (' ', None);

pub struct Canvas {
    pub count: usize,
    width: usize,
    step: usize,
    offset: usize,
    cols: usize,
    rows: usize,
    height: usize,
    max_height: usize,
    orientation: Orientation,
    mode: Mode,
    layout: StereoLayout,
    stereo: bool,
    background: Option<Rgb>,
    grid: Vec<Cell>,
    previous: Vec<Cell>,
    // Cells written by the current / previous compose. Drawing only
    // visits the union of the two (new cells plus cells to erase)
    // instead of scanning the whole grid, so a huge terminal with a
    // few bars costs per drawn cell, not per screen cell. `stamps`
    // dedupes writes within one compose by frame epoch.
    touched: Vec<usize>,
    prev_touched: Vec<usize>,
    candidates: Vec<usize>,
    stamps: Vec<u32>,
    epoch: u32,
    full_redraw: bool,
    peak: Vec<f32>,
    peak_age: Vec<f32>,
    out: String,
}

impl Canvas {
    pub fn new(cols: usize, rows: usize, view: &View, stereo: bool) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let horiz = view.orientation.horizontal();
        let span = if horiz { rows } else { cols };
        let rows_layout = stereo && view.layout == StereoLayout::Rows;
        let mut width = view.width.max(1);
        let mut gap = view.gap;
        let fit = ((span + gap) / (width.min(span) + gap)).max(1);
        // An explicit bar count is honoured as given, including odd
        // counts in stereo (the channel split is floor/ceil, matching
        // the analyzer). Width/gap shrink to make room before any bar
        // is dropped; bars only go when even width 1 / gap 0 cannot
        // fit them in the terminal. Circle bars live on a ring and
        // need no linear fit, so they keep the requested count within
        // 1..=512.
        let mut count = match view.mode {
            Mode::Circle => {
                if view.bars == 0 {
                    64
                } else {
                    view.bars.clamp(1, 512)
                }
            }
            _ if view.bars > 0 => view.bars,
            _ if rows_layout => fit.min(256) * 2,
            _ => fit.min(512),
        };
        if view.bars > 0 && view.mode != Mode::Circle {
            let per = if rows_layout {
                count.div_ceil(2)
            } else {
                count
            };
            let needed = |w: usize, g: usize| {
                per.saturating_mul(w)
                    .saturating_add(per.saturating_sub(1).saturating_mul(g))
            };
            while needed(width, gap) > span && gap > 0 {
                gap -= 1;
            }
            while needed(width, gap) > span && width > 1 {
                width -= 1;
            }
            if needed(width, gap) > span {
                count = if rows_layout { span * 2 } else { span };
            }
        } else {
            width = width.min(span);
        }
        count = count.max(1);
        let step = width + gap;
        let per_row = if rows_layout && view.mode != Mode::Circle {
            count.div_ceil(2)
        } else {
            count
        };
        let used = if view.mode == Mode::Circle {
            0
        } else {
            per_row
                .saturating_sub(1)
                .saturating_mul(step)
                .saturating_add(width)
        };
        let offset = if view.center && used < span {
            (span - used) / 2
        } else {
            0
        };
        let value_span = if horiz { cols } else { rows };
        let height = extent(value_span, view.max_height);
        let mut out = String::from("\x1b[0m");
        if let Some([r, g, b]) = view.background {
            write!(out, "\x1b[48;2;{r};{g};{b}m").unwrap();
        }
        out.push_str("\x1b[2J");
        Self {
            count,
            width,
            step,
            offset,
            cols,
            rows,
            height,
            max_height: view.max_height,
            orientation: view.orientation,
            mode: view.mode,
            layout: view.layout,
            stereo,
            background: view.background,
            grid: vec![BLANK; cols * rows],
            previous: vec![BLANK; cols * rows],
            touched: Vec::new(),
            prev_touched: Vec::new(),
            candidates: Vec::new(),
            stamps: vec![0; cols * rows],
            epoch: 0,
            full_redraw: false,
            peak: vec![0.; count],
            peak_age: vec![0.; count],
            out,
        }
    }

    // Carry peak markers over from the previous canvas (resize or a
    // mode/layout/orientation key), resampled to the new bar count.
    // In stereo each channel half resamples separately so markers do
    // not smear across the channel seam.
    pub fn inherit_peaks(&mut self, old: &Canvas) {
        if old.stereo && self.stereo && old.count > 1 && self.count > 1 {
            let old_mid = old.count / 2;
            let mid = self.count / 2;
            let mut peak = resample(&old.peak[..old_mid], mid);
            peak.extend(resample(&old.peak[old_mid..], self.count - mid));
            let mut age = resample(&old.peak_age[..old_mid], mid);
            age.extend(resample(&old.peak_age[old_mid..], self.count - mid));
            self.peak = peak;
            self.peak_age = age;
        } else {
            self.peak = resample(&old.peak, self.count);
            self.peak_age = resample(&old.peak_age, self.count);
        }
    }

    fn put(&mut self, x: isize, y: isize, ch: char, color: Option<Rgb>) {
        if x >= 0 && y >= 0 && (x as usize) < self.cols && (y as usize) < self.rows {
            let idx = y as usize * self.cols + x as usize;
            self.grid[idx] = (ch, color);
            if self.stamps[idx] != self.epoch {
                self.stamps[idx] = self.epoch;
                self.touched.push(idx);
            }
        }
    }

    // Colour rule: a horizontal gradient, when set, alone decides the
    // colour, by position along the bar-order axis (`along_t`), so one
    // screen column is one colour in every layout, rows included, and
    // it never blends with the vertical palette (palette=mono plus a
    // horizontal gradient used to grey the horizontal colours out).
    // Without it, the vertical gradient by height decides, then the
    // plain foreground.
    fn color(&self, view: &View, height_t: f32, along_t: f32) -> Option<Rgb> {
        if !view.horizontal.is_empty() {
            return gradient(&view.horizontal, along_t).or(view.foreground);
        }
        gradient(&view.gradient, height_t).or(view.foreground)
    }

    fn rows_layout(&self) -> bool {
        self.stereo && self.layout == StereoLayout::Rows && self.count > 1
    }
    fn value_span(&self) -> usize {
        if self.orientation.horizontal() {
            self.cols
        } else {
            self.rows
        }
    }
    fn along_span(&self) -> usize {
        if self.orientation.horizontal() {
            self.rows
        } else {
            self.cols
        }
    }
    // Growth direction of a plain bar in screen cells along the value
    // axis: bottom grows up (-1), top down (+1), left rightwards (+1),
    // right leftwards (-1).
    fn normal_dir(&self) -> isize {
        match self.orientation {
            Orientation::Bottom | Orientation::Right => -1,
            Orientation::Top | Orientation::Left => 1,
        }
    }
    // Rows layout: each channel owns one half of the screen along the
    // value axis. The left channel takes the half whose outward
    // direction matches the orientation (bottom: top half growing up,
    // the historical layout; top flips both halves, left/right rotate
    // the split onto the horizontal axis), the right channel the
    // other half. Halves are equal; on an odd span the centre line
    // stays empty. Returns (segment start, segment length, baseline
    // origin, growth direction, max extent under max_height).
    fn channel_half(&self, first: bool) -> (usize, usize, isize, isize, usize) {
        let span = self.value_span();
        let half = span / 2;
        let negative = first == (self.normal_dir() < 0);
        let ext = extent(half, self.max_height);
        if negative {
            (0, half, half as isize - 1, -1, ext)
        } else {
            (span - half, half, (span - half) as isize, 1, ext)
        }
    }
    // Mirror geometry inside one segment: two equal sides growing
    // outward from the segment centre, together at most
    // `total_extent` cells (max_height), centre line empty on odd
    // lengths. Returns (origin, dir, extent) per side.
    fn mirror_sides(
        &self,
        start: usize,
        len: usize,
        total_extent: usize,
    ) -> [(isize, isize, usize); 2] {
        let side = total_extent / 2;
        [
            (start as isize + (len / 2) as isize - 1, -1, side),
            ((start + len - len / 2) as isize, 1, side),
        ]
    }

    // One bar growing from a baseline. `origin` is the cell coordinate of
    // the baseline along the value axis, `dir` is +1 or -1 in screen
    // cells, `along` is the first cell across the bar.
    #[allow(clippy::too_many_arguments)]
    fn bar(
        &mut self,
        view: &View,
        value: f32,
        along: usize,
        origin: isize,
        dir: isize,
        height: usize,
        peak: Option<f32>,
    ) {
        if height == 0 {
            return;
        }
        const BOTTOM: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        const TOP: [char; 9] = [' ', '▔', '▔', '▀', '▀', '▀', '█', '█', '█'];
        const LEFT: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
        const RIGHT: [char; 9] = [' ', '▕', '▕', '▐', '▐', '▐', '█', '█', '█'];
        let horiz = self.orientation.horizontal();
        let glyphs = match (horiz, dir) {
            (false, -1) => BOTTOM,
            (false, _) => TOP,
            (true, 1) => LEFT,
            (true, _) => RIGHT,
        };
        let eighths = ((value.clamp(0., 1.) * (height * 8) as f32).round() as usize)
            .max(view.idle_heads as usize);
        let cells = eighths.div_ceil(8);
        let along_den = (self.along_span() - 1).max(1) as f32;
        let height_den = (height - 1).max(1) as f32;
        for seg in 0..cells {
            let size = eighths.saturating_sub(8 * seg).min(8);
            if size == 0 {
                break;
            }
            let ch = match self.mode {
                Mode::Blocks => '█',
                Mode::Dots => '●',
                _ => glyphs[size],
            };
            let at = origin + dir * seg as isize;
            for k in 0..self.width {
                let color = self.color(
                    view,
                    seg as f32 / height_den,
                    (along + k) as f32 / along_den,
                );
                let (x, y) = if horiz {
                    (at, (along + k) as isize)
                } else {
                    ((along + k) as isize, at)
                };
                self.put(x, y, ch, color);
            }
        }
        if let Some(peak) = peak {
            if peak > 0.001 {
                let seg = ((peak.clamp(0., 1.) * height as f32).ceil() as isize - 1).max(0);
                let at = origin + dir * seg;
                let ch = if horiz { '│' } else { '─' };
                // The marker sits on the bar tip cell only when the
                // bar itself has fallen below it.
                if seg as usize >= cells {
                    for k in 0..self.width {
                        let color = self
                            .color(
                                view,
                                seg as f32 / height_den,
                                (along + k) as f32 / along_den,
                            )
                            .map(|c| blend(c, [255, 255, 255], 0.45));
                        let (x, y) = if horiz {
                            (at, (along + k) as isize)
                        } else {
                            ((along + k) as isize, at)
                        };
                        self.put(x, y, ch, color);
                    }
                }
            }
        }
    }


    // Plot one circle point. A point on the centre axis of an
    // even-sized rectangle straddles both centre cells; a single
    // cell there could never be mirror-symmetric.
    #[allow(clippy::too_many_arguments)]
    fn circle_put(
        &mut self,
        rect: (usize, usize, usize, usize),
        cx: f32,
        cy: f32,
        dx: f32,
        dy: f32,
        ch: char,
        color: Option<Rgb>,
    ) {
        let (x0, y0, w, h) = rect;
        let xs: [isize; 2] = if dx.abs() < 0.001 && w % 2 == 0 {
            [(w / 2 - 1) as isize, (w / 2) as isize]
        } else {
            let x = symmetric_round(cx, dx);
            [x, x]
        };
        let ys: [isize; 2] = if dy.abs() < 0.001 && h % 2 == 0 {
            [(h / 2 - 1) as isize, (h / 2) as isize]
        } else {
            let y = symmetric_round(cy, dy);
            [y, y]
        };
        for x in xs {
            for y in ys {
                self.put(x0 as isize + x, y0 as isize + y, ch, color);
            }
        }
    }

    // One circle inside a rectangle (the whole screen, or one channel
    // half in rows layout). `levels` are this circle's bars,
    // `first_index` their offset in the full level/peak arrays.
    fn circle(
        &mut self,
        view: &View,
        levels: &[f32],
        first_index: usize,
        rect: (usize, usize, usize, usize),
    ) {
        let (_, _, w, h) = rect;
        if w == 0 || h == 0 || levels.is_empty() {
            return;
        }
        // Centre between the middle cells and a radius that keeps the
        // ring inside the rectangle on both axes (x is doubled for
        // cell aspect), scaled by max_height.
        let cx = (w - 1) as f32 / 2.;
        let cy = (h - 1) as f32 / 2.;
        let max_r = ((h - 1) as f32 / 2.)
            .min((w - 1) as f32 / 4.)
            * self.max_height.min(100) as f32
            / 100.;
        let base = max_r * 0.38;
        for (j, &value) in levels.iter().enumerate() {
            let i = first_index + j;
            let angle = -std::f32::consts::FRAC_PI_2
                + std::f32::consts::TAU * j as f32 / levels.len() as f32;
            let (sin, cos) = angle.sin_cos();
            let along_t = j as f32 / (levels.len() - 1).max(1) as f32;
            // With idle heads off a silent bar draws nothing, not even
            // its base-ring segment.
            if view.idle_heads || value > 0. {
                let tip = base + value.clamp(0., 1.) * (max_r - base);
                let mut r = base;
                while r <= tip {
                    let t = (r - base) / (max_r - base).max(0.001);
                    let ch = if r + 0.5 > tip { '●' } else { '•' };
                    let color = self.color(view, t, along_t);
                    self.circle_put(rect, cx, cy, cos * r * 2., sin * r, ch, color);
                    r += 0.5;
                }
                // Land exactly on the tip so a full-level bar reaches
                // the limiting edge instead of stopping a step short.
                let color = self.color(view, value.clamp(0., 1.), along_t);
                self.circle_put(rect, cx, cy, cos * tip * 2., sin * tip, '●', color);
            }
            if view.peaks && self.peak[i] > value + 0.01 {
                let r = base + self.peak[i].clamp(0., 1.) * (max_r - base);
                let color = self
                    .color(view, self.peak[i], along_t)
                    .map(|c| blend(c, [255, 255, 255], 0.45));
                self.circle_put(rect, cx, cy, cos * r * 2., sin * r, '○', color);
            }
        }
    }

    // One wave line: `levels` interpolated between bar centres, drawn
    // from `origin` along `dir` with at most `height` cells of
    // amplitude, plus peak markers at the bar centres.
    #[allow(clippy::too_many_arguments)]
    fn wave_line(
        &mut self,
        view: &View,
        levels: &[f32],
        first_index: usize,
        origin: isize,
        dir: isize,
        height: usize,
    ) {
        if height == 0 || levels.is_empty() {
            return;
        }
        let horiz = self.orientation.horizontal();
        let span = self.along_span();
        let (offset, step, width) = (self.offset, self.step, self.width);
        let centre = |j: usize| offset + j * step + width / 2;
        let height_den = (height - 1).max(1) as f32;
        let along_den = (span - 1).max(1) as f32;
        let seg_of = |value: f32| {
            ((value.clamp(0., 1.) * height as f32).round() as isize - 1).max(0)
        };
        for x in 0..span {
            // Interpolate the level between neighbouring bar centres,
            // within this channel only.
            let pos = if levels.len() <= 1 {
                0.
            } else {
                ((x as f32 - centre(0) as f32) / step as f32)
                    .clamp(0., (levels.len() - 1) as f32)
            };
            let j = pos as usize;
            let frac = pos - j as f32;
            let a = levels.get(j).copied().unwrap_or(0.);
            let b = levels.get(j + 1).copied().unwrap_or(a);
            let value = a * (1. - frac) + b * frac;
            // Idle heads off: silence draws no baseline dots.
            if !view.idle_heads && value <= 0. {
                continue;
            }
            let seg = seg_of(value);
            let color = self.color(view, seg as f32 / height_den, x as f32 / along_den);
            let at = origin + dir * seg;
            let (px, py) = if horiz {
                (at, x as isize)
            } else {
                (x as isize, at)
            };
            self.put(px, py, '●', color);
        }
        if view.peaks {
            for (j, &value) in levels.iter().enumerate() {
                let peak = self.peak[first_index + j];
                if peak <= 0.001 || peak <= value + 0.001 {
                    continue;
                }
                let seg = ((peak.clamp(0., 1.) * height as f32).ceil() as isize - 1).max(0);
                // Skip when the line itself already reaches the marker
                // cell, unless the line is suppressed as idle.
                if seg <= seg_of(value) && (view.idle_heads || value > 0.) {
                    continue;
                }
                let along = centre(j);
                if along >= span {
                    continue;
                }
                let color = self
                    .color(view, seg as f32 / height_den, along as f32 / along_den)
                    .map(|c| blend(c, [255, 255, 255], 0.45));
                let at = origin + dir * seg;
                let (px, py) = if horiz {
                    (at, along as isize)
                } else {
                    (along as isize, at)
                };
                self.put(px, py, if horiz { '│' } else { '─' }, color);
            }
        }
    }

    fn compose(&mut self, levels: &[f32], view: &View, dt: f32) {
        // Clear only the cells the previous frame drew; everything
        // else in the grid is already blank.
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
        for i in 0..self.prev_touched.len() {
            let idx = self.prev_touched[i];
            self.grid[idx] = BLANK;
        }
        self.touched.clear();
        // Peak tracking runs in every mode; markers draw where they fit.
        for (i, &value) in levels.iter().enumerate().take(self.count) {
            if value >= self.peak[i] {
                self.peak[i] = value;
                self.peak_age[i] = 0.;
            } else {
                self.peak_age[i] += dt;
                if self.peak_age[i] > view.peak_hold {
                    // peak_fall 0 means the marker drops straight to
                    // the current level once the hold expires; it must
                    // not hang at the old peak forever.
                    self.peak[i] = if view.peak_fall <= 0. {
                        value
                    } else {
                        (self.peak[i] - view.peak_fall * dt).max(value)
                    };
                }
            }
        }
        let peak = |canvas: &Self, i: usize| {
            if view.peaks {
                Some(canvas.peak[i])
            } else {
                None
            }
        };
        let levels = &levels[..levels.len().min(self.count)];
        let rows_layout = self.rows_layout();
        let left = self.count / 2;
        match self.mode {
            Mode::Circle => {
                if rows_layout {
                    // One circle per channel, each in its own half
                    // along the value axis.
                    let horiz = self.orientation.horizontal();
                    for (first, slice, first_index) in [
                        (true, &levels[..left.min(levels.len())], 0),
                        (false, &levels[left.min(levels.len())..], left),
                    ] {
                        let (start, len, ..) = self.channel_half(first);
                        let rect = if horiz {
                            (start, 0, len, self.rows)
                        } else {
                            (0, start, self.cols, len)
                        };
                        self.circle(view, slice, first_index, rect);
                    }
                } else {
                    self.circle(view, levels, 0, (0, 0, self.cols, self.rows));
                }
            }
            Mode::Wave => {
                if rows_layout {
                    // Two lines, one per channel half.
                    for (first, slice, first_index) in [
                        (true, &levels[..left.min(levels.len())], 0),
                        (false, &levels[left.min(levels.len())..], left),
                    ] {
                        let (_, _, origin, dir, ext) = self.channel_half(first);
                        self.wave_line(view, slice, first_index, origin, dir, ext);
                    }
                } else {
                    let dir = self.normal_dir();
                    let origin = if dir < 0 {
                        self.value_span() as isize - 1
                    } else {
                        0
                    };
                    self.wave_line(view, levels, 0, origin, dir, self.height);
                }
            }
            Mode::Mirror => {
                if rows_layout {
                    // Mirror inside each channel's own half.
                    for (first, slice, first_index) in [
                        (true, &levels[..left.min(levels.len())], 0),
                        (false, &levels[left.min(levels.len())..], left),
                    ] {
                        let (start, len, _, _, ext) = self.channel_half(first);
                        let sides = self.mirror_sides(start, len, ext);
                        for (j, &value) in slice.iter().enumerate() {
                            let along = self.offset + j * self.step;
                            let p = peak(self, first_index + j);
                            for (origin, dir, side) in sides {
                                self.bar(view, value, along, origin, dir, side, p);
                            }
                        }
                    }
                } else {
                    let sides = self.mirror_sides(0, self.value_span(), self.height);
                    for (i, &value) in levels.iter().enumerate() {
                        let along = self.offset + i * self.step;
                        let p = peak(self, i);
                        for (origin, dir, side) in sides {
                            self.bar(view, value, along, origin, dir, side, p);
                        }
                    }
                }
            }
            _ => {
                if rows_layout {
                    for (first, slice, first_index) in [
                        (true, &levels[..left.min(levels.len())], 0),
                        (false, &levels[left.min(levels.len())..], left),
                    ] {
                        let (_, _, origin, dir, ext) = self.channel_half(first);
                        for (j, &value) in slice.iter().enumerate() {
                            let along = self.offset + j * self.step;
                            let p = peak(self, first_index + j);
                            self.bar(view, value, along, origin, dir, ext, p);
                        }
                    }
                } else {
                    let dir = self.normal_dir();
                    let origin = if dir < 0 {
                        self.value_span() as isize - 1
                    } else {
                        0
                    };
                    for (i, &value) in levels.iter().enumerate() {
                        let along = self.offset + i * self.step;
                        let p = peak(self, i);
                        self.bar(view, value, along, origin, dir, self.height, p);
                    }
                }
            }
        }
    }

    pub fn draw(
        &mut self,
        levels: &[f32],
        view: &View,
        dt: f32,
        output: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        // A background change without a new canvas repaints everything
        // once: clear with the new background and force every cell out.
        // The first frame needs no such pass; the constructor already
        // queued the clear and `previous` starts blank.
        if view.background != self.background {
            self.background = view.background;
            self.out.push_str("\x1b[0m");
            match view.background {
                Some([r, g, b]) => write!(self.out, "\x1b[48;2;{r};{g};{b}m").unwrap(),
                None => self.out.push_str("\x1b[49m"),
            }
            self.out.push_str("\x1b[2J");
            self.previous.fill(('\0', None));
            self.full_redraw = true;
        }
        self.compose(levels, view, dt);
        // Visit only cells that changed hands: drawn now or drawn last
        // frame (to erase). Sorted into screen order for the cursor.
        let mut candidates = std::mem::take(&mut self.candidates);
        candidates.clear();
        if self.full_redraw {
            candidates.extend(0..self.grid.len());
            self.full_redraw = false;
        } else {
            candidates.extend_from_slice(&self.touched);
            candidates.extend_from_slice(&self.prev_touched);
            candidates.sort_unstable();
            candidates.dedup();
        }
        let mut last_color: Option<Option<Rgb>> = None;
        let mut cursor: Option<(usize, usize)> = None;
        for idx in candidates.iter().copied() {
            let cell = self.grid[idx];
            if cell == self.previous[idx] {
                continue;
            }
            self.previous[idx] = cell;
            let (x, y) = (idx % self.cols, idx / self.cols);
            if cursor != Some((x, y)) {
                write!(self.out, "\x1b[{};{}H", y + 1, x + 1).unwrap();
            }
            let color = if cell.0 == ' ' { None } else { cell.1 };
            if last_color != Some(color) {
                match color {
                    Some([r, g, b]) => write!(self.out, "\x1b[38;2;{r};{g};{b}m").unwrap(),
                    None => self.out.push_str("\x1b[39m"),
                }
                last_color = Some(color);
            }
            self.out.push(cell.0);
            cursor = Some((x + 1, y));
        }
        candidates.clear();
        self.candidates = candidates;
        std::mem::swap(&mut self.touched, &mut self.prev_touched);
        if !self.out.is_empty() {
            if view.sync {
                output.write_all(b"\x1b[?2026h")?;
            }
            output.write_all(self.out.as_bytes())?;
            if view.sync {
                output.write_all(b"\x1b[?2026l")?;
            }
            output.flush()?;
            self.out.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(view: &View, cols: usize, rows: usize, levels: &[f32]) -> String {
        let mut canvas = Canvas::new(cols, rows, view, true);
        let mut out = Vec::new();
        canvas.draw(levels, view, 1. / 60., &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }
    #[test]
    fn tiny_frame_and_no_idle_repaint() {
        let view = View::default();
        let mut canvas = Canvas::new(1, 1, &view, true);
        let mut out = Vec::new();
        canvas.draw(&[1.], &view, 0.016, &mut out).unwrap();
        assert!(out.ends_with("█".as_bytes()));
        out.clear();
        canvas.draw(&[1.], &view, 0.016, &mut out).unwrap();
        assert!(out.is_empty());
        canvas.draw(&[0.], &view, 0.016, &mut out).unwrap();
        assert!(out.ends_with("▁".as_bytes()));
    }
    #[test]
    fn orientations_draw_from_each_side() {
        for (o, want) in [
            (Orientation::Top, "\x1b[1;2H"),
            (Orientation::Left, "\x1b[1;1H"),
            (Orientation::Right, "\x1b[1;1H"),
        ] {
            let view = View {
                bars: 1,
                width: 1,
                gap: 0,
                orientation: o,
                ..View::default()
            };
            let text = frame(&view, 4, 2, &[1.]);
            assert!(text.contains(want), "{o:?}: {text:?}");
        }
    }
    #[test]
    fn centered_bars_with_gradient() {
        let view = View {
            bars: 2,
            gap: 2,
            ..View::default()
        };
        let text = frame(&view, 10, 3, &[1., 1.]);
        assert!(text.contains("38;2;89;204;51m"));
        assert!(text.contains("38;2;204;51;51m"));
        assert!(text.contains('█'));
    }
    #[test]
    fn modes_render_their_glyphs() {
        let levels = [0.2, 0.6, 1., 0.4, 0.8, 0.3, 0.9, 0.5];
        for (mode, glyph) in [
            (Mode::Blocks, '█'),
            (Mode::Dots, '●'),
            (Mode::Wave, '●'),
            (Mode::Mirror, '█'),
            (Mode::Circle, '●'),
        ] {
            let view = View {
                mode,
                bars: 8,
                width: 1,
                gap: 0,
                ..View::default()
            };
            let text = frame(&view, 40, 20, &levels);
            assert!(text.contains(glyph), "{mode:?}");
            assert!(text.contains("38;2;"), "{mode:?} has no truecolor");
        }
    }
    #[test]
    fn mirror_grows_both_ways() {
        let view = View {
            mode: Mode::Mirror,
            bars: 1,
            width: 1,
            gap: 0,
            ..View::default()
        };
        let text = frame(&view, 4, 10, &[1.]);
        // Topmost and bottommost rows both carry a block.
        assert!(text.contains("\x1b[1;"), "{text:?}");
        assert!(text.contains("\x1b[10;"), "{text:?}");
    }
    #[test]
    fn peak_marker_holds_then_falls() {
        let view = View {
            bars: 1,
            width: 1,
            gap: 0,
            peaks: true,
            peak_hold: 0.1,
            peak_fall: 1.,
            ..View::default()
        };
        let mut canvas = Canvas::new(4, 10, &view, false);
        let mut out = Vec::new();
        canvas.draw(&[1.], &view, 0.016, &mut out).unwrap();
        out.clear();
        // Bar drops, marker stays at the top during the hold.
        canvas.draw(&[0.1], &view, 0.05, &mut out).unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(text.contains('─'), "{text:?}");
        assert_eq!(canvas.peak[0], 1.);
        // After the hold it falls.
        for _ in 0..30 {
            canvas.draw(&[0.1], &view, 0.05, &mut out).unwrap();
        }
        assert!(canvas.peak[0] < 0.5, "peak {}", canvas.peak[0]);
    }
    #[test]
    fn stereo_rows_use_both_halves() {
        let view = View {
            bars: 4,
            width: 1,
            gap: 0,
            layout: StereoLayout::Rows,
            ..View::default()
        };
        let mut canvas = Canvas::new(10, 10, &view, true);
        assert_eq!(canvas.count, 4);
        let mut out = Vec::new();
        canvas
            .draw(&[1., 1., 1., 1.], &view, 0.016, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[1;"), "top half: {text:?}");
        assert!(text.contains("\x1b[10;"), "bottom half: {text:?}");
    }
    #[test]
    fn palettes_parse() {
        for name in PALETTES {
            assert!(palette(name).is_some_and(|p| p.len() >= 3), "{name}");
        }
        assert!(palette("nope").is_none());
        assert!(Mode::parse("circle") == Some(Mode::Circle));
        assert!(Mode::parse("nope").is_none());
    }
    fn drawn(canvas: &Canvas) -> Vec<(usize, usize, char)> {
        canvas
            .grid
            .iter()
            .enumerate()
            .filter(|(_, c)| c.0 != ' ')
            .map(|(i, c)| (i % canvas.cols, i / canvas.cols, c.0))
            .collect()
    }
    fn canvas_with(view: &View, cols: usize, rows: usize, levels: &[f32]) -> Canvas {
        let mut canvas = Canvas::new(cols, rows, view, true);
        let mut out = Vec::new();
        canvas.draw(levels, view, 1. / 60., &mut out).unwrap();
        canvas
    }
    #[test]
    fn tiny_terminals_never_panic_in_any_mode() {
        // Rows at height 1 and mirror at width 1 used to underflow
        // height - 1 in debug builds.
        for mode in [
            Mode::Bars,
            Mode::Blocks,
            Mode::Dots,
            Mode::Wave,
            Mode::Mirror,
            Mode::Circle,
        ] {
            for orientation in [
                Orientation::Bottom,
                Orientation::Top,
                Orientation::Left,
                Orientation::Right,
            ] {
                for layout in [StereoLayout::Mirror, StereoLayout::Split, StereoLayout::Rows] {
                    let view = View {
                        mode,
                        orientation,
                        layout,
                        bars: 4,
                        width: 1,
                        gap: 0,
                        peaks: true,
                        ..View::default()
                    };
                    for (cols, rows) in [(1, 1), (1, 5), (5, 1), (2, 2), (1, 2), (2, 1)] {
                        let mut canvas = Canvas::new(cols, rows, &view, true);
                        let mut out = Vec::new();
                        canvas
                            .draw(&[1., 0.5, 0., 1.], &view, 0.016, &mut out)
                            .unwrap();
                        canvas
                            .draw(&[0., 0., 0., 0.], &view, 0.016, &mut out)
                            .unwrap();
                    }
                }
            }
        }
    }
    #[test]
    fn rows_layout_works_in_wave_mirror_and_flipped_orientations() {
        let base = View {
            bars: 4,
            width: 1,
            gap: 0,
            layout: StereoLayout::Rows,
            idle_heads: false,
            ..View::default()
        };
        // Left channel loud, right silent: only the left half draws.
        let levels = [1., 1., 0., 0.];
        // Bars, bottom: left half is the top; top flips it to the bottom.
        let c = canvas_with(&base, 10, 10, &levels);
        assert!(drawn(&c).iter().all(|&(_, y, _)| y < 5), "{:?}", drawn(&c));
        let view = View {
            orientation: Orientation::Top,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        assert!(drawn(&c).iter().all(|&(_, y, _)| y >= 5), "{:?}", drawn(&c));
        // Left orientation splits along columns, left channel on the
        // right growing rightwards; right orientation mirrors that.
        let view = View {
            orientation: Orientation::Left,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        assert!(!drawn(&c).is_empty() && drawn(&c).iter().all(|&(x, _, _)| x >= 5));
        let view = View {
            orientation: Orientation::Right,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        assert!(!drawn(&c).is_empty() && drawn(&c).iter().all(|&(x, _, _)| x < 5));
        // Wave: two lines, the silent channel's half stays empty, and
        // the loud line reaches the top of its half.
        let view = View {
            mode: Mode::Wave,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        let cells = drawn(&c);
        assert!(cells.iter().all(|&(_, y, _)| y < 5), "{cells:?}");
        assert!(cells.iter().any(|&(_, y, _)| y == 0), "{cells:?}");
        let view = View {
            mode: Mode::Wave,
            orientation: Orientation::Top,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        let cells = drawn(&c);
        assert!(cells.iter().all(|&(_, y, _)| y >= 5), "{cells:?}");
        assert!(cells.iter().any(|&(_, y, _)| y == 9), "{cells:?}");
        // Mirror mirrors inside the channel half: both edges of the
        // top half draw, nothing below the centre.
        let view = View {
            mode: Mode::Mirror,
            ..base.clone()
        };
        let c = canvas_with(&view, 10, 10, &levels);
        let cells = drawn(&c);
        assert!(cells.iter().all(|&(_, y, _)| y < 5), "{cells:?}");
        assert!(cells.iter().any(|&(_, y, _)| y == 0), "{cells:?}");
        assert!(cells.iter().any(|&(_, y, _)| y == 4), "{cells:?}");
        // Circle: one ring per channel half.
        let view = View {
            mode: Mode::Circle,
            ..base
        };
        let c = canvas_with(&view, 20, 10, &levels);
        let cells = drawn(&c);
        assert!(!cells.is_empty() && cells.iter().all(|&(_, y, _)| y < 5), "{cells:?}");
    }
    #[test]
    fn circle_is_symmetric_and_inside_the_screen() {
        let view = View {
            mode: Mode::Circle,
            bars: 8,
            width: 1,
            gap: 0,
            ..View::default()
        };
        for (cols, rows) in [(40, 20), (41, 21), (20, 40), (39, 19)] {
            let c = canvas_with(&view, cols, rows, &[1.; 8]);
            let cells: std::collections::HashSet<(usize, usize)> =
                drawn(&c).iter().map(|&(x, y, _)| (x, y)).collect();
            assert!(!cells.is_empty());
            for &(x, y) in &cells {
                assert!(cells.contains(&(cols - 1 - x, y)), "{cols}x{rows} x-mirror {x},{y}");
                assert!(cells.contains(&(x, rows - 1 - y)), "{cols}x{rows} y-mirror {x},{y}");
            }
            // Full level reaches both edges of the limiting axis
            // without clipping past them.
            if cols >= 2 * rows - 2 {
                assert!(cells.iter().any(|&(_, y)| y == 0), "{cols}x{rows}");
                assert!(cells.iter().any(|&(_, y)| y == rows - 1), "{cols}x{rows}");
            } else {
                assert!(cells.iter().any(|&(x, _)| x == 0), "{cols}x{rows}");
                assert!(cells.iter().any(|&(x, _)| x == cols - 1), "{cols}x{rows}");
            }
        }
    }
    #[test]
    fn max_height_applies_to_mirror_rows_and_circle() {
        // Mirror at 50% of 20 rows occupies the middle 10.
        let view = View {
            mode: Mode::Mirror,
            bars: 1,
            width: 1,
            gap: 0,
            max_height: 50,
            idle_heads: false,
            ..View::default()
        };
        let c = canvas_with(&view, 4, 20, &[1.]);
        let cells = drawn(&c);
        assert!(cells.iter().all(|&(_, y, _)| (5..15).contains(&y)), "{cells:?}");
        assert!(cells.iter().any(|&(_, y, _)| y == 5));
        assert!(cells.iter().any(|&(_, y, _)| y == 14));
        // Rows at 50%: each channel uses half of its half, by the centre.
        let view = View {
            mode: Mode::Bars,
            bars: 4,
            layout: StereoLayout::Rows,
            ..view.clone()
        };
        let c = canvas_with(&view, 10, 20, &[1., 1., 1., 1.]);
        let cells = drawn(&c);
        assert!(cells.iter().all(|&(_, y, _)| (5..15).contains(&y)), "{cells:?}");
        // Circle at 50% stays in the middle half vertically.
        let view = View {
            mode: Mode::Circle,
            bars: 8,
            layout: StereoLayout::Mirror,
            ..view
        };
        let c = canvas_with(&view, 40, 20, &[1.; 8]);
        let cells = drawn(&c);
        assert!(!cells.is_empty());
        assert!(cells.iter().all(|&(_, y, _)| (4..16).contains(&y)), "{cells:?}");
    }
    #[test]
    fn wave_and_circle_respect_idle_heads_off() {
        for mode in [Mode::Wave, Mode::Circle] {
            let view = View {
                mode,
                bars: 8,
                width: 1,
                gap: 0,
                idle_heads: false,
                ..View::default()
            };
            let c = canvas_with(&view, 40, 20, &[0.; 8]);
            assert!(drawn(&c).is_empty(), "{mode:?} drew at silence");
            let view = View {
                idle_heads: true,
                ..view
            };
            let c = canvas_with(&view, 40, 20, &[0.; 8]);
            assert!(!drawn(&c).is_empty(), "{mode:?} idle heads missing");
        }
    }
    #[test]
    fn wave_draws_peak_markers() {
        let view = View {
            mode: Mode::Wave,
            bars: 4,
            width: 1,
            gap: 0,
            peaks: true,
            peak_hold: 10.,
            ..View::default()
        };
        let mut canvas = Canvas::new(10, 10, &view, true);
        let mut out = Vec::new();
        canvas.draw(&[1., 1., 1., 1.], &view, 0.016, &mut out).unwrap();
        canvas.draw(&[0.1; 4], &view, 0.016, &mut out).unwrap();
        let cells = drawn(&canvas);
        assert!(cells.iter().any(|&(_, y, ch)| ch == '─' && y == 0), "{cells:?}");
    }
    #[test]
    fn peak_fall_zero_drops_after_hold() {
        let view = View {
            bars: 1,
            width: 1,
            gap: 0,
            peaks: true,
            peak_hold: 0.1,
            peak_fall: 0.,
            ..View::default()
        };
        let mut canvas = Canvas::new(4, 10, &view, false);
        let mut out = Vec::new();
        canvas.draw(&[1.], &view, 0.016, &mut out).unwrap();
        canvas.draw(&[0.1], &view, 0.05, &mut out).unwrap();
        assert_eq!(canvas.peak[0], 1., "marker must hold first");
        canvas.draw(&[0.1], &view, 0.1, &mut out).unwrap();
        assert_eq!(canvas.peak[0], 0.1, "fall 0 drops to current level");
    }
    #[test]
    fn explicit_bars_shrink_width_gap_and_keep_odd_counts() {
        // 32 bars of width 2 gap 1 need 95 cells; in 80 the gap goes
        // first and all 32 bars stay.
        let view = View {
            bars: 32,
            width: 2,
            gap: 1,
            ..View::default()
        };
        let c = Canvas::new(80, 10, &view, true);
        assert_eq!(c.count, 32);
        assert_eq!((c.width, c.step), (2, 2));
        // In 50 cells the width shrinks too.
        let c = Canvas::new(50, 10, &view, true);
        assert_eq!(c.count, 32);
        assert_eq!(c.width, 1);
        // Odd stereo counts survive.
        let view = View {
            bars: 31,
            width: 1,
            gap: 0,
            ..View::default()
        };
        assert_eq!(Canvas::new(80, 10, &view, true).count, 31);
        let view = View {
            layout: StereoLayout::Rows,
            ..view.clone()
        };
        assert_eq!(Canvas::new(80, 10, &view, true).count, 31);
        // Circle honours the requested count within 1..=512.
        for (bars, want) in [(1, 1), (3, 3), (7, 7), (512, 512), (1000, 512)] {
            let view = View {
                mode: Mode::Circle,
                bars,
                ..View::default()
            };
            assert_eq!(Canvas::new(40, 20, &view, true).count, want, "bars {bars}");
        }
        // Physically impossible counts still cap at the terminal.
        let view = View {
            bars: 100,
            width: 1,
            gap: 0,
            ..View::default()
        };
        assert_eq!(Canvas::new(40, 10, &view, true).count, 40);
    }
    #[test]
    fn mirror_and_rows_halves_are_equal_on_odd_spans() {
        // Mirror on 11 rows: 5 + 5 with the centre row empty.
        let view = View {
            mode: Mode::Mirror,
            bars: 1,
            width: 1,
            gap: 0,
            idle_heads: false,
            ..View::default()
        };
        let c = canvas_with(&view, 4, 11, &[1.]);
        let ys: Vec<usize> = drawn(&c).iter().map(|&(_, y, _)| y).collect();
        assert!(ys.contains(&0) && ys.contains(&10) && !ys.contains(&5), "{ys:?}");
        // Rows on 11 rows likewise.
        let view = View {
            mode: Mode::Bars,
            bars: 4,
            layout: StereoLayout::Rows,
            ..view.clone()
        };
        let c = canvas_with(&view, 10, 11, &[1., 1., 1., 1.]);
        let ys: Vec<usize> = drawn(&c).iter().map(|&(_, y, _)| y).collect();
        assert!(ys.contains(&0) && ys.contains(&10) && !ys.contains(&5), "{ys:?}");
        // Horizontal mirror on 11 columns.
        let view = View {
            mode: Mode::Mirror,
            bars: 1,
            orientation: Orientation::Left,
            layout: StereoLayout::Mirror,
            ..view
        };
        let c = canvas_with(&view, 11, 4, &[1.]);
        let xs: Vec<usize> = drawn(&c).iter().map(|&(x, _, _)| x).collect();
        assert!(xs.contains(&0) && xs.contains(&10) && !xs.contains(&5), "{xs:?}");
    }
    #[test]
    fn horizontal_gradient_is_one_colour_per_column() {
        let view = View {
            bars: 4,
            width: 1,
            gap: 0,
            layout: StereoLayout::Rows,
            center: false,
            gradient: palette("mono").unwrap(),
            horizontal: vec![[255, 0, 0], [0, 0, 255]],
            ..View::default()
        };
        let c = canvas_with(&view, 10, 10, &[1., 1., 1., 1.]);
        // Same column, left channel (top half) and right channel
        // (bottom half): identical colour, the pure horizontal stop,
        // not blended with the mono vertical palette.
        let top = c.grid[0].1;
        let bottom = c.grid[9 * 10].1;
        assert_eq!(top, Some([255, 0, 0]));
        assert_eq!(top, bottom);
        assert_eq!(c.color(&view, 1., 0.), Some([255, 0, 0]));
        assert_eq!(c.color(&view, 0., 1.), Some([0, 0, 255]));
    }
    #[test]
    fn palette_index_finds_named_palettes_only() {
        for (i, name) in PALETTES.iter().enumerate() {
            assert_eq!(palette_index(&palette(name).unwrap()), Some(i), "{name}");
        }
        assert_eq!(palette_index(&[[1, 2, 3], [4, 5, 6]]), None);
        assert_eq!(palette_index(&[]), None);
    }
    #[test]
    fn inherit_peaks_resamples_across_resize() {
        let view = View {
            bars: 4,
            width: 1,
            gap: 0,
            peaks: true,
            peak_hold: 10.,
            ..View::default()
        };
        let mut old = Canvas::new(10, 10, &view, true);
        let mut out = Vec::new();
        old.draw(&[1., 0.5, 0., 0.], &view, 0.016, &mut out).unwrap();
        old.draw(&[0.1, 0.1, 0., 0.], &view, 0.05, &mut out).unwrap();
        let view8 = View {
            bars: 8,
            ..view.clone()
        };
        let mut new = Canvas::new(20, 10, &view8, true);
        new.inherit_peaks(&old);
        assert_eq!(new.peak.len(), 8);
        assert_eq!(new.peak[0], 1.);
        assert!(new.peak[..4].iter().any(|&p| p > 0.4));
        // Silent right channel stays silent: no smear across the seam.
        assert!(new.peak[4..].iter().all(|&p| p == 0.), "{:?}", new.peak);
        assert!(new.peak_age[0] > 0., "age carried over");
    }
    #[test]
    fn huge_terminal_draws_only_touched_cells() {
        let view = View {
            bars: 8,
            width: 1,
            gap: 0,
            ..View::default()
        };
        let mut canvas = Canvas::new(2000, 500, &view, true);
        let mut out = Vec::new();
        canvas
            .draw(&[0.5; 8], &view, 0.016, &mut out)
            .unwrap();
        // Output and bookkeeping scale with drawn cells, not the
        // million-cell grid.
        assert!(out.len() < 20_000, "first frame {} bytes", out.len());
        assert!(canvas.prev_touched.len() < 5_000);
        out.clear();
        canvas
            .draw(&[0.5; 8], &view, 0.016, &mut out)
            .unwrap();
        assert!(out.is_empty(), "unchanged frame repainted");
        // A background change forces one full repaint with the new
        // background sequence.
        let view_bg = View {
            background: Some([10, 20, 30]),
            ..view.clone()
        };
        canvas
            .draw(&[0.5; 8], &view_bg, 0.016, &mut out)
            .unwrap();
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(text.contains("[48;2;10;20;30m"), "bg sequence missing");
        assert!(text.contains("[2J"));
        out.clear();
        canvas
            .draw(&[0.5; 8], &view_bg, 0.016, &mut out)
            .unwrap();
        assert!(out.is_empty(), "frame after bg change repainted");
    }
}
