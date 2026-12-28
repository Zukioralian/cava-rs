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

pub struct Spectrum {
    pub channels: Channels,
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
}
impl Default for Spectrum {
    fn default() -> Self {
        Self {
            channels: Channels::Stereo,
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
            if index < mid {
                (mid - 1 - index, mid, Channels::Left)
            } else {
                (index - mid, count - mid, Channels::Right)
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
impl Analyzer {
    pub fn new(cfg: &Spectrum, count: usize) -> Self {
        let bands: Vec<_> = (0..count).map(|i| cfg.band(i, count)).collect();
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
            for i in 1..self.target.len() {
                self.target[i] = self.target[i].max(self.target[i - 1] * factor);
            }
            for i in (1..self.target.len()).rev() {
                self.target[i - 1] = self.target[i - 1].max(self.target[i] * factor);
            }
        }
    }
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
        if cfg.autosens > 0. && peak > 0.0001 {
            let wanted = (1.05 / peak).min(100.);
            if self.gain == 0. || wanted < self.gain {
                self.gain = wanted;
            } else {
                self.gain = wanted.min(self.gain * (1. + dt * cfg.autosens * 0.35));
            }
        }
        let gain = if cfg.autosens > 0. { self.gain } else { 4. } * cfg.sensitivity;
        let attack = dt / (dt + 0.025 * cfg.noise);
        let gravity = 2. / (0.02 + 0.48 * cfg.noise).powi(2);
        for ((v, speed), target) in self
            .heights
            .iter_mut()
            .zip(&mut self.velocity)
            .zip(&self.target)
        {
            let goal = (target * gain).min(1.);
            if goal >= *v || cfg.noise == 0. {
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
}
