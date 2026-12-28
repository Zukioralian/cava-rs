use std::fmt::Write;

pub type Rgb = [u8; 3];
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Orientation { Bottom, Top, Left, Right }
impl Orientation {
    pub fn next(self) -> Self { match self { Self::Bottom=>Self::Right, Self::Right=>Self::Top, Self::Top=>Self::Left, Self::Left=>Self::Bottom } }
    pub fn horizontal(self) -> bool { matches!(self, Self::Left|Self::Right) }
}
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
            gradient: vec![[89, 204, 51], [204, 204, 51], [204, 51, 51]],
            horizontal: vec![],
            sync: false,
            orientation: Orientation::Bottom,
        }
    }
}
fn gradient(stops: &[Rgb], i: usize, count: usize) -> Option<Rgb> {
    let last = stops.len().checked_sub(1)?;
    let t = i as f32 * last as f32 / count.saturating_sub(1).max(1) as f32;
    let a = t as usize;
    Some(blend(stops[a], stops[(a + 1).min(last)], t.fract()))
}
fn blend(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| (a[i] as f32 * (1. - t) + b[i] as f32 * t).round() as u8)
}

pub struct Canvas {
    pub count: usize,
    width: usize,
    step: usize,
    offset: usize,
    cols: usize,
    rows: usize,
    height: usize,
    orientation: Orientation,
    previous: Vec<usize>,
    colors: Vec<Option<Rgb>>,
    horizontal: Vec<Option<Rgb>>,
    out: String,
}
impl Canvas {
    pub fn new(cols: usize, rows: usize, view: &View, stereo: bool) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let horiz = view.orientation.horizontal();
        let span = if horiz { rows } else { cols };
        let width = view.width.min(span);
        let step = width + view.gap;
        let fit = (span + view.gap) / step;
        let mut count = fit.min(if view.bars == 0 { 512 } else { view.bars });
        if stereo && count > 1 {
            count -= count % 2;
        }
        count = count.max(1);
        let offset = if view.center {
            (span - ((count - 1) * step + width)) / 2
        } else {
            0
        };
        let value_span = if horiz { cols } else { rows };
        let height = (value_span * view.max_height / 100).max(1);
        let colors = (0..height)
            .map(|i| gradient(&view.gradient, i, height))
            .collect();
        let horizontal = (0..count)
            .map(|i| gradient(&view.horizontal, i, count))
            .collect();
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
            orientation: view.orientation,
            previous: vec![0; count],
            colors,
            horizontal,
            out,
        }
    }
    pub fn draw(
        &mut self,
        levels: &[f32],
        view: &View,
        output: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        const BOTTOM: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        const TOP: [char; 9] = [' ', '▔', '🮂', '🮃', '▀', '🮄', '🮅', '🮆', '█'];
        const LEFT: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
        const RIGHT: [char; 9] = [' ', '▕', '🮇', '🮈', '▐', '🮉', '🮊', '🮋', '█'];
        let glyphs = match self.orientation {
            Orientation::Bottom => BOTTOM,
            Orientation::Top => TOP,
            Orientation::Left => LEFT,
            Orientation::Right => RIGHT,
        };
        let mut last = None;
        for (i, (&value, prev)) in levels.iter().zip(&mut self.previous).enumerate() {
            let new =
                ((value * (self.height * 8) as f32).round() as usize).max(view.idle_heads as usize);
            if new == *prev {
                continue;
            }
            let old = std::mem::replace(prev, new);
            for seg in (old.min(new) / 8)..old.max(new).div_ceil(8) {
                let size = new.saturating_sub(8 * seg).min(8);
                if size != 0 {
                    let color = match (self.colors[seg], self.horizontal[i]) {
                        (Some(v), Some(h)) => {
                            Some(blend(h, v, seg as f32 / (self.height - 1).max(1) as f32))
                        }
                        (v, h) => v.or(h).or(view.foreground),
                    };
                    if color != last {
                        if let Some([r, g, b]) = color {
                            write!(self.out, "\x1b[38;2;{r};{g};{b}m").unwrap();
                        }
                        last = color;
                    }
                }
                let along = self.offset + i * self.step;
                if self.orientation.horizontal() {
                    for k in 0..self.width {
                        let x = if self.orientation == Orientation::Left { 1 + seg } else { self.cols - seg };
                        write!(self.out, "\x1b[{};{x}H{}", 1 + along + k, glyphs[size]).unwrap();
                    }
                } else {
                    let y = if self.orientation == Orientation::Bottom { self.rows - seg } else { 1 + seg };
                    write!(self.out, "\x1b[{y};{}H", 1 + along).unwrap();
                    for _ in 0..self.width { self.out.push(glyphs[size]); }
                }
            }
        }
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
    #[test]
    fn tiny_frame_and_no_idle_repaint() {
        let view = View::default();
        let mut canvas = Canvas::new(1, 1, &view, true);
        let mut out = Vec::new();
        canvas.draw(&[1.], &view, &mut out).unwrap();
        assert!(out.ends_with("\x1b[1;1H█".as_bytes()));
        out.clear();
        canvas.draw(&[1.], &view, &mut out).unwrap();
        assert!(out.is_empty());
        canvas.draw(&[0.], &view, &mut out).unwrap();
        assert!(out.ends_with("\x1b[1;1H▁".as_bytes()));
    }
    #[test]
    fn orientations_draw_from_each_side() {
        for (o, want) in [(Orientation::Top,"\x1b[1;2H"),(Orientation::Left,"\x1b[1;1H"),(Orientation::Right,"\x1b[1;4H")] {
            let view = View { bars: 1, width: 1, gap: 0, orientation: o, ..View::default() };
            let mut canvas = Canvas::new(4, 2, &view, false);
            let mut out = Vec::new();
            canvas.draw(&[1.], &view, &mut out).unwrap();
            assert!(String::from_utf8(out).unwrap().contains(want), "{o:?}");
        }
    }
    #[test]
    fn centered_bars_with_gradient() {
        let view = View {
            bars: 2,
            gap: 2,
            ..View::default()
        };
        let mut canvas = Canvas::new(10, 3, &view, true);
        let mut out = Vec::new();
        canvas.draw(&[1., 1.], &view, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("38;2;89;204;51m\x1b[3;3H██"));
        assert!(text.contains("38;2;204;51;51m\x1b[1;7H██"));
    }
}
