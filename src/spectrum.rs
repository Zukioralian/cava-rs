use crate::audio::{Frame, RATE};
use std::f32::consts::TAU;

const LONG: usize = 4096;
const SHORT: usize = 1024;

#[derive(Clone, Copy, PartialEq)]
pub enum Channels {
    Stereo,
    Average,
    Left,
    Right,
}

// How the two channels share the bar row. Mirror is the classic cava
// layout: left channel reversed on the left half, right on the right.
// Split keeps both channels in ascending frequency order side by side.
// Rows gives each channel its own half of the screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum StereoLayout {
    Mirror,
    Split,
    Rows,
}
impl StereoLayout {
    pub fn next(self) -> Self {
        match self {
            Self::Mirror => Self::Split,
            Self::Split => Self::Rows,
            Self::Rows => Self::Mirror,
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "mirror" => Some(Self::Mirror),
            "split" => Some(Self::Split),
            "rows" => Some(Self::Rows),
            _ => None,
        }
    }
}

pub struct Spectrum {
    pub channels: Channels,
    pub layout: StereoLayout,
    pub reverse: bool,
    pub low: f32,
    pub high: f32,
    pub sensitivity: f32,
    pub autosens: f32,
    pub noise: f32,
    pub spread: f32,
    pub waves: bool,
    pub decibel: bool,
    pub eq: Vec<f32>,
    // Seconds; 0 keeps the legacy noise_reduction behaviour.
    pub attack: f32,
    pub release: f32,
    // Bars below this fraction of full scale are gated to zero.
    pub noise_floor: f32,
    pub autogain: bool,
}
impl Default for Spectrum {
    fn default() -> Self {
        Self {
            channels: Channels::Stereo,
            layout: StereoLayout::Mirror,
            reverse: false,
            low: 50.,
            high: 8000.,
            sensitivity: 1.,
            autosens: 1.,
            noise: 0.77,
            spread: 0.,
            waves: false,
            decibel: false,
            eq: Vec::new(),
            attack: 0.,
            release: 0.,
            noise_floor: 0.,
            autogain: true,
        }
    }
}

// Pack L and R into the real and imaginary parts of a single radix-2 FFT.
struct Transform {
    work: Vec<[f32; 2]>,
    roots: Vec<[f32; 2]>,
    window: Vec<(usize, f32)>,
}
impl Transform {
    fn new(n: usize) -> Self {
        let step = TAU / n as f32;
        let roots = (0..n / 2)
            .map(|k| {
                let (sin, cos) = (-step * k as f32).sin_cos();
                [cos, sin]
            })
            .collect();
        let window = (0..n)
            .map(|k: usize| {
                let reversed = k.reverse_bits() >> (usize::BITS - n.ilog2());
                let hann = 1. - (step * k as f32).cos();
                (reversed, hann / (32768. * n as f32))
            })
            .collect();
        Self {
            work: vec![[0.; 2]; n],
            roots,
            window,
        }
    }
    fn run(&mut self, ring: &[Frame], head: usize) {
        let n = self.work.len();
        for (i, &(index, weight)) in self.window.iter().enumerate() {
            let [l, r] = ring[(head + LONG - n + i) & (LONG - 1)];
            self.work[index] = [l as f32 * weight, r as f32 * weight];
        }
        self.fft();
    }
    // For bass-only bins below 500 Hz, integrate four frames before sampling
    // at 12 kHz. The window stays 85 ms long at a quarter of the FFT size.
    fn run_bass(&mut self, ring: &[Frame], head: usize) {
        for (i, &(index, weight)) in self.window.iter().enumerate() {
            let mut left = 0i32;
            let mut right = 0i32;
            for j in 0..4 {
                let [l, r] = ring[(head + 4 * i + j) & (LONG - 1)];
                left += i32::from(l);
                right += i32::from(r);
            }
            self.work[index] = [left as f32 * weight * 0.25, right as f32 * weight * 0.25];
        }
        self.fft();
    }
    fn fft(&mut self) {
        let n = self.work.len();
        let mut half = 1;
        while half < n {
            let step = n / (half * 2);
            for chunk in self.work.chunks_exact_mut(half * 2) {
                let (left, right) = chunk.split_at_mut(half);
                for (i, (a, b)) in left.iter_mut().zip(right).enumerate() {
                    let [c, s] = self.roots[i * step];
                    let x = b[0] * c - b[1] * s;
                    let y = b[0] * s + b[1] * c;
                    *b = [a[0] - x, a[1] - y];
                    a[0] += x;
                    a[1] += y;
                }
            }
            half *= 2;
        }
    }
    fn power(&self, k: usize, channel: Channels) -> f32 {
        let [a, b] = self.work[k];
        let [c, d] = self.work[self.work.len() - k];
        let [x, y] = match channel {
            Channels::Left => [a + c, b - d],
            Channels::Right => [b + d, c - a],
            _ => [(a + c + b + d) * 0.5, (b - d + c - a) * 0.5],
        };
        x * x + y * y
    }
}

struct Band {
    first: usize,
    end: usize,
    short: bool,
    channel: Channels,
    weight: f32,
}

impl Spectrum {
    fn band(&self, index: usize, count: usize) -> Band {
        let (mut i, n, channel) = if self.channels == Channels::Stereo && count > 1 {
            let mid = count / 2;
            match self.layout {
                StereoLayout::Mirror if index < mid => (mid - 1 - index, mid, Channels::Left),
                StereoLayout::Mirror => (index - mid, count - mid, Channels::Right),
                _ if index < mid => (index, mid, Channels::Left),
                _ => (index - mid, count - mid, Channels::Right),
            }
        } else {
            (index, count, self.channels)
        };
        if self.reverse {
            i = n - 1 - i;
        }
        let edge = |i: usize| self.low * (self.high / self.low).powf(i as f32 / n as f32);
        let (lo, hi) = (edge(i), edge(i + 1));
        // Shorten the window only where bands are wide enough for a coarser FFT.
        let short = lo >= 350. && hi - lo >= RATE as f32 / SHORT as f32;
        let size = if short { SHORT } else { LONG };
        let bin = |hz: f32| (hz * size as f32 / RATE as f32).round() as usize;
        let first = bin(lo).clamp(1, size / 2 - 1);
        let end = bin(hi).clamp(first + 1, size / 2);
        let eq = self.eq.get(i * self.eq.len() / n).copied().unwrap_or(1.);
        Band {
            first,
            end,
            short,
            channel,
            // Normalize for bandwidth without erasing broadband treble.
            weight: eq * (lo / 100.).powf(0.22) / ((end - first) as f32).sqrt(),
        }
    }
}

pub struct Analyzer {
    history: Vec<Frame>,
    head: usize,
    tail: usize,
    missing: f32,
    bass: Option<Transform>,
    treble: Option<Transform>,
    bands: Vec<Band>,
    target: Vec<f32>,
    heights: Vec<f32>,
    velocity: Vec<f32>,
    gain: f32,
}
// Resample a per-bar vector to a new bar count by linear interpolation
// over bar position, so a resize or key press does not restart the
// picture from zero. A single old bar repeats; a single new bar takes
// the middle old one.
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

// Resample heights/velocity/target, keeping the two channels apart:
// in stereo the bar row is two channel halves (left first, then right,
// matching Spectrum::band), and interpolating across the seam would
// smear one channel into the other.
fn resample_channels(old: &[f32], old_stereo: bool, cfg: &Spectrum, count: usize) -> Vec<f32> {
    if old_stereo && cfg.channels == Channels::Stereo && old.len() > 1 && count > 1 {
        let old_mid = old.len() / 2;
        let mid = count / 2;
        let mut out = resample(&old[..old_mid], mid);
        out.extend(resample(&old[old_mid..], count - mid));
        out
    } else {
        resample(old, count)
    }
}

impl Analyzer {
    fn transforms(bands: &[Band]) -> (Option<Transform>, Option<Transform>) {
        let bass = bands
            .iter()
            .filter(|b| !b.short)
            .map(|b| b.end)
            .max()
            .map(|end| {
                Transform::new(if end <= 500 * LONG / RATE {
                    LONG / 4
                } else {
                    LONG
                })
            });
        let treble = bands.iter().any(|b| b.short).then(|| Transform::new(SHORT));
        (bass, treble)
    }
    pub fn new(cfg: &Spectrum, count: usize) -> Self {
        let bands: Vec<_> = (0..count).map(|i| cfg.band(i, count)).collect();
        let (bass, treble) = Self::transforms(&bands);
        Self {
            history: vec![[0; 2]; LONG],
            head: 0,
            tail: 0,
            missing: 0.,
            bass,
            treble,
            bands,
            target: vec![0.; count],
            heights: vec![0.; count],
            velocity: vec![0.; count],
            gain: 0.,
        }
    }
    // Rebuild bands and FFTs for a new config/bar count (resize, mode or
    // layout key) without losing the running state: sample history, ring
    // position, tail, autogain and the per-bar heights/velocity/target
    // (resampled to the new count) all carry over, so the picture does
    // not collapse and regrow on every key press.
    pub fn reconfigure(&mut self, cfg: &Spectrum, count: usize) {
        let old_stereo = self
            .bands
            .iter()
            .any(|b| matches!(b.channel, Channels::Left | Channels::Right));
        self.heights = resample_channels(&self.heights, old_stereo, cfg, count);
        self.velocity = resample_channels(&self.velocity, old_stereo, cfg, count);
        self.target = resample_channels(&self.target, old_stereo, cfg, count);
        self.bands = (0..count).map(|i| cfg.band(i, count)).collect();
        let (bass, treble) = Self::transforms(&self.bands);
        self.bass = bass;
        self.treble = treble;
    }
    fn analyze(&mut self, cfg: &Spectrum) {
        if let Some(fft) = &mut self.bass {
            if fft.work.len() == LONG {
                fft.run(&self.history, self.head);
            } else {
                fft.run_bass(&self.history, self.head);
            }
        }
        if let Some(fft) = &mut self.treble {
            fft.run(&self.history, self.head);
        }
        for (target, b) in self.target.iter_mut().zip(&self.bands) {
            let fft = if b.short { &self.treble } else { &self.bass }
                .as_ref()
                .unwrap();
            let amplitude: f32 = (b.first..b.end)
                .map(|k| fft.power(k, b.channel).sqrt())
                .sum();
            let value = amplitude * b.weight;
            *target = if cfg.decibel {
                (1. + value.max(1e-6).log10() / 3.).max(0.)
            } else {
                value
            };
        }
        if cfg.spread > 0. || cfg.waves {
            let factor = if cfg.waves {
                0.72
            } else {
                1. / (1. + cfg.spread)
            };
            // Smooth each channel half separately: the seam between the
            // left and right halves is not a frequency neighbour, and a
            // loud left channel must not bleed into the right bars.
            let len = self.target.len();
            let ranges: &[(usize, usize)] =
                if cfg.channels == Channels::Stereo && len > 1 {
                    &[(0, len / 2), (len / 2, len)]
                } else {
                    &[(0, len)]
                };
            for &(lo, hi) in ranges {
                for i in lo + 1..hi {
                    self.target[i] = self.target[i].max(self.target[i - 1] * factor);
                }
                for i in (lo + 1..hi).rev() {
                    self.target[i - 1] = self.target[i - 1].max(self.target[i] * factor);
                }
            }
        }
    }
    #[cfg(test)]
    pub fn bar_count(&self) -> usize {
        self.bands.len()
    }
    pub fn idle(&self) -> bool {
        self.tail == 0 && self.heights.iter().all(|&v| v == 0.)
    }
    pub fn tick(&mut self, frames: &[Frame], dt: f32, cfg: &Spectrum) -> &[f32] {
        if frames.is_empty() {
            self.missing += dt;
            if self.missing > 0.04 && self.tail != 0 {
                self.history.fill([0; 2]);
                self.tail = 0;
                self.target.fill(0.);
            }
        } else {
            self.missing = 0.;
            let active = frames.iter().flatten().any(|x| x.unsigned_abs() > 1);
            if active || self.tail != 0 {
                for &frame in frames.iter().rev().take(LONG).rev() {
                    self.history[self.head] = frame;
                    self.head = (self.head + 1) & (LONG - 1);
                }
                self.tail = if active {
                    LONG
                } else {
                    self.tail.saturating_sub(frames.len())
                };
                if self.tail > 0 {
                    self.analyze(cfg);
                } else {
                    self.target.fill(0.);
                }
            }
        }
        let peak = self.target.iter().copied().fold(0., f32::max);
        if cfg.autogain && cfg.autosens > 0. && peak > 0.0001 {
            let wanted = (1.05 / peak).min(100.);
            if self.gain == 0. || wanted < self.gain {
                self.gain = wanted;
            } else {
                // Recover upwards at ~1.5/s (doubling in ~0.46 s at
                // autosens 1): after a loud passage the bars come back
                // in a couple of seconds instead of ten-plus, while the
                // instant drop above still prevents clipping. Much
                // faster than this pumps audibly in quiet gaps.
                self.gain = wanted.min(self.gain * (1. + dt * cfg.autosens * 1.5));
            }
        }
        let gain = if cfg.autogain && cfg.autosens > 0. {
            self.gain
        } else {
            4.
        } * cfg.sensitivity;
        let tau = if cfg.attack > 0. {
            cfg.attack
        } else {
            0.025 * cfg.noise
        };
        let attack = dt / (dt + tau);
        let gravity = 2. / (0.02 + 0.48 * cfg.noise).powi(2);
        for ((v, speed), target) in self
            .heights
            .iter_mut()
            .zip(&mut self.velocity)
            .zip(&self.target)
        {
            let mut goal = (target * gain).min(1.);
            // noise_floor is a fraction; 1.0 (100 in the config) gates
            // everything to zero instead of dividing by (1 - floor).
            let floor = if cfg.noise_floor.is_nan() {
                0.
            } else {
                cfg.noise_floor.clamp(0., 1.)
            };
            if floor >= 1. {
                goal = 0.;
            } else if floor > 0. {
                goal = ((goal - floor) / (1. - floor)).clamp(0., 1.);
            }
            if goal >= *v {
                *v += (goal - *v) * attack;
                *speed = 0.;
            } else if cfg.release > 0. {
                // An explicit release time constant applies even at
                // noise_reduction 0; it used to be skipped there and
                // bars fell instantly.
                *v += (goal - *v) * (dt / (dt + cfg.release));
                *speed = 0.;
            } else if cfg.noise == 0. {
                // No smoothing and no release: fall with the attack
                // coefficient, which is 1 (instant) unless an attack
                // time was set explicitly.
                *v += (goal - *v) * attack;
                *speed = 0.;
            } else {
                *speed += gravity * dt * v.max(0.12);
                *v = goal.max(*v - *speed * dt);
            }
        }
        &self.heights
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(hz: f32) -> Vec<Frame> {
        (0..LONG)
            .map(|i| {
                [
                    (9000. * (TAU * hz * i as f32 / RATE as f32).sin()) as i16,
                    0,
                ]
            })
            .collect()
    }
    #[test]
    fn stereo_tones_and_silence() {
        let cfg = Spectrum::default();
        for hz in [94., 1500.] {
            let mut a = Analyzer::new(&cfg, 32);
            let v = a.tick(&tone(hz), 1. / 60., &cfg);
            let i = (0..32).max_by(|&i, &j| v[i].total_cmp(&v[j])).unwrap();
            assert!(v[i] > 0.35 && v[16..].iter().all(|&x| x < 0.001));
            let band = &a.bands[i];
            let k =
                (hz * if band.short { SHORT } else { LONG } as f32 / RATE as f32).round() as usize;
            assert!((band.first..band.end).contains(&k));
            let mut prev = a.heights[i];
            for _ in 0..40 {
                let now = a.tick(&[], 1. / 60., &cfg)[i];
                assert!(now <= prev + 0.0001 || a.tail > 0);
                assert!(prev - now < 0.12);
                prev = now;
            }
            assert!(a.idle());
        }
    }
    #[test]
    fn split_and_rows_keep_channel_order() {
        for layout in [StereoLayout::Split, StereoLayout::Rows] {
            let cfg = Spectrum {
                layout,
                ..Spectrum::default()
            };
            let mut a = Analyzer::new(&cfg, 32);
            let v = a.tick(&tone(94.), 1. / 60., &cfg);
            // Left tone lands in the left half, low frequencies first.
            let i = (0..16).max_by(|&i, &j| v[i].total_cmp(&v[j])).unwrap();
            assert!(
                i < 4 && v[16..].iter().all(|&x| x < 0.001),
                "{layout:?} peak {i}"
            );
        }
        // Mirror puts the same bass peak next to the centre instead.
        let cfg = Spectrum::default();
        let mut a = Analyzer::new(&cfg, 32);
        let v = a.tick(&tone(94.), 1. / 60., &cfg);
        let i = (0..16).max_by(|&i, &j| v[i].total_cmp(&v[j])).unwrap();
        assert!(i > 11, "mirror peak {i}");
    }
    #[test]
    fn noise_floor_gates_quiet_bars() {
        let mut cfg = Spectrum {
            autosens: 0.,
            noise: 0.,
            noise_floor: 0.99,
            ..Spectrum::default()
        };
        let mut a = Analyzer::new(&cfg, 16);
        let v = a.tick(&tone(94.), 0.02, &cfg);
        assert!(v.iter().all(|&x| x == 0.));
        cfg.noise_floor = 0.;
        let v = a.tick(&tone(94.), 0.02, &cfg);
        assert!(v.iter().any(|&x| x > 0.));
    }
    #[test]
    fn attack_and_release_time_constants() {
        let cfg = Spectrum {
            autosens: 0.,
            attack: 1.0,
            release: 0.001,
            ..Spectrum::default()
        };
        let mut a = Analyzer::new(&cfg, 16);
        let slow = a
            .tick(&tone(94.), 1. / 60., &cfg)
            .iter()
            .copied()
            .fold(0., f32::max);
        let cfg_fast = Spectrum {
            attack: 0.0001,
            ..cfg
        };
        let mut b = Analyzer::new(&cfg_fast, 16);
        let fast = b
            .tick(&tone(94.), 1. / 60., &cfg_fast)
            .iter()
            .copied()
            .fold(0., f32::max);
        assert!(slow < fast * 0.2, "slow {slow} fast {fast}");
        // Fast release drops close to zero in a few frames of silence.
        for _ in 0..10 {
            b.tick(&[], 1. / 60., &cfg_fast);
        }
        assert!(b.heights.iter().all(|&x| x < 0.05));
    }
    #[test]
    fn manual_gain_scales_amplitude() {
        let mut cfg = Spectrum {
            autosens: 0.,
            sensitivity: 0.1,
            noise: 0.,
            ..Spectrum::default()
        };
        let mut a = Analyzer::new(&cfg, 16);
        let low = a
            .tick(&tone(94.), 0.02, &cfg)
            .iter()
            .copied()
            .fold(0., f32::max);
        cfg.sensitivity *= 2.;
        let high = a
            .tick(&tone(94.), 0.02, &cfg)
            .iter()
            .copied()
            .fold(0., f32::max);
        assert!(low > 0. && (high - 2. * low).abs() < 0.001);
    }
    #[test]
    fn release_applies_at_zero_noise_reduction() {
        // noise_reduction 0 used to skip the release branch entirely and
        // bars fell instantly despite an explicit release time.
        let cfg = Spectrum {
            autosens: 0.,
            noise: 0.,
            release: 0.5,
            ..Spectrum::default()
        };
        let mut a = Analyzer::new(&cfg, 8);
        a.heights.fill(1.);
        a.target.fill(0.);
        let v = a.tick(&[], 0.05, &cfg);
        // dt/(dt+release) = 0.05/0.55, so ~0.91 remains, not 0.
        assert!(v.iter().all(|&x| x > 0.85 && x < 0.95), "{v:?}");
        // Without release, noise 0 still falls instantly.
        let cfg = Spectrum {
            release: 0.,
            ..cfg
        };
        let mut b = Analyzer::new(&cfg, 8);
        b.heights.fill(1.);
        b.target.fill(0.);
        assert!(b.tick(&[], 0.05, &cfg).iter().all(|&x| x == 0.));
    }
    #[test]
    fn noise_floor_100_gates_to_zero_without_nan() {
        for floor in [1., 1.5] {
            let cfg = Spectrum {
                autosens: 0.,
                noise: 0.,
                noise_floor: floor,
                ..Spectrum::default()
            };
            let mut a = Analyzer::new(&cfg, 16);
            let v = a.tick(&tone(94.), 0.02, &cfg);
            assert!(
                v.iter().all(|&x| x == 0. && x.is_finite()),
                "floor {floor}: {v:?}"
            );
        }
    }
    #[test]
    fn waves_and_spread_stay_inside_their_channel() {
        for (waves, spread) in [(true, 0.), (false, 100.)] {
            let cfg = Spectrum {
                waves,
                spread,
                ..Spectrum::default()
            };
            let mut a = Analyzer::new(&cfg, 32);
            let v = a.tick(&tone(94.), 1. / 60., &cfg);
            assert!(v[..16].iter().any(|&x| x > 0.1), "left silent {v:?}");
            assert!(
                v[16..].iter().all(|&x| x < 0.001),
                "waves {waves} spread {spread} leaked right: {:?}",
                &v[16..]
            );
        }
    }
    #[test]
    fn autogain_recovers_quickly_after_loud_sound() {
        let cfg = Spectrum::default();
        let mut a = Analyzer::new(&cfg, 16);
        a.tick(&tone(94.), 1. / 60., &cfg);
        // Simulate gain crushed by a loud passage, then a steady tone:
        // one second of recovery must multiply gain several-fold (the
        // old 0.35/s rate only managed ~1.4x).
        a.gain = 0.001;
        for _ in 0..60 {
            a.tick(&tone(94.), 1. / 60., &cfg);
        }
        assert!(a.gain > 0.003, "gain only recovered to {}", a.gain);
    }
    #[test]
    fn reconfigure_preserves_state_and_resamples() {
        let cfg = Spectrum::default();
        let mut a = Analyzer::new(&cfg, 32);
        a.tick(&tone(94.), 1. / 60., &cfg);
        let history = a.history.clone();
        let (head, tail, gain) = (a.head, a.tail, a.gain);
        let peak_before = a.heights.iter().copied().fold(0., f32::max);
        assert!(peak_before > 0.1 && gain > 0.);
        // Resize to an odd count and change the band range at once.
        let cfg2 = Spectrum {
            low: 40.,
            high: 12000.,
            layout: StereoLayout::Rows,
            ..Spectrum::default()
        };
        a.reconfigure(&cfg2, 25);
        assert_eq!(a.bar_count(), 25);
        assert_eq!(a.heights.len(), 25);
        assert_eq!(a.velocity.len(), 25);
        assert_eq!(a.history, history);
        assert_eq!((a.head, a.tail, a.gain), (head, tail, gain));
        let peak_after = a.heights.iter().copied().fold(0., f32::max);
        assert!(peak_after > peak_before * 0.5, "{peak_before} -> {peak_after}");
        // Right channel was silent and resampling must not smear the
        // left channel across the seam (left half is 25/2 = 12 bars).
        assert!(a.heights[12..].iter().all(|&x| x < 0.001), "{:?}", a.heights);
        // And it keeps working afterwards.
        let v = a.tick(&tone(94.), 1. / 60., &cfg2);
        assert_eq!(v.len(), 25);
        assert!(v.iter().any(|&x| x > 0.1));
    }
}
