//! Loudness, true peak and stereo correlation of one track, allocation-free so `push` runs on
//! the audio thread. The K-weighting and the 4x true-peak interpolator come from
//! ~/dev/ai-mastering/dsp (analysis.rs, chain.rs). Loudness is an ungated ~3 s average with
//! RBJ-derived BS.1770 filters: an estimate for mixing, not a certified meter.

use std::f32::consts::{PI, TAU};

/// Reported for silence.
pub const FLOOR_DB: f32 = -100.0;
const EPS: f32 = 1e-12;
const TP_TAPS: usize = 8;
const TP_PHASES: usize = 3;

fn flush(v: f32) -> f32 {
    if v.abs() < 1e-30 {
        0.0
    } else {
        v
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    c: [f32; 5],
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let [b0, b1, b2, a1, a2] = self.c;
        let y = b0 * x + b1 * self.x1 + b2 * self.x2 - a1 * self.y1 - a2 * self.y2;
        self.x2 = flush(self.x1);
        self.x1 = x;
        self.y2 = flush(self.y1);
        self.y1 = flush(y);
        y
    }

    fn clear(&mut self) {
        (self.x1, self.x2, self.y1, self.y2) = (0.0, 0.0, 0.0, 0.0);
    }
}

/// BS.1770 stage 1: +3.99 dB high shelf at 1682 Hz (RBJ, S = 1).
fn k_shelf(sr: f32) -> [f32; 5] {
    let a = 10.0f32.powf(3.989_843_8 / 40.0);
    let (sin_w, cos_w) = (TAU * 1_681.974_5 / sr).sin_cos();
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * sin_w * 0.5 * 2.0f32.sqrt();
    let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
    [
        a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha) / a0,
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w) / a0,
        a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha) / a0,
        2.0 * ((a - 1.0) - (a + 1.0) * cos_w) / a0,
        ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha) / a0,
    ]
}

/// BS.1770 stage 2: high-pass at 38 Hz (RBJ, Q = 0.5).
fn k_highpass(sr: f32) -> [f32; 5] {
    let (sin_w, cos_w) = (TAU * 38.135_1 / sr).sin_cos();
    let alpha = sin_w;
    let a0 = 1.0 + alpha;
    let b0 = (1.0 + cos_w) * 0.5;
    [
        b0 / a0,
        -(1.0 + cos_w) / a0,
        b0 / a0,
        -2.0 * cos_w / a0,
        (1.0 - alpha) / a0,
    ]
}

fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-6 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// Three Lanczos fractional-delay FIRs at 1/4, 1/2 and 3/4 between the centre taps.
fn interpolation_coeffs() -> [[f32; TP_TAPS]; TP_PHASES] {
    let mut coeffs = [[0.0f32; TP_TAPS]; TP_PHASES];
    let center = (TP_TAPS as f32 - 1.0) * 0.5;
    for (p, row) in coeffs.iter_mut().enumerate() {
        let d = (p + 1) as f32 / (TP_PHASES + 1) as f32 - 0.5;
        for (k, w) in row.iter_mut().enumerate() {
            let x = k as f32 - center + d;
            *w = if x.abs() >= 4.0 {
                0.0
            } else {
                sinc(x) * sinc(x / 4.0)
            };
        }
        let sum: f32 = row.iter().sum();
        row.iter_mut().for_each(|w| *w /= sum);
    }
    coeffs
}

pub struct Meter {
    k: [[Biquad; 2]; 2],
    mean_square: f32,
    a_loud: f32,
    e_lr: f32,
    e_l2: f32,
    e_r2: f32,
    a_corr: f32,
    hist: [[f32; TP_TAPS]; 2],
    idx: usize,
    coeffs: [[f32; TP_TAPS]; TP_PHASES],
    /// Decaying true-peak envelope (linear).
    peak: f32,
    peak_release: f32,
}

impl Meter {
    pub fn new(sample_rate: f32) -> Self {
        let sr = sample_rate.max(1.0);
        let mut chain = [Biquad::default(); 2];
        chain[0].c = k_shelf(sr);
        chain[1].c = k_highpass(sr);
        Meter {
            k: [chain; 2],
            mean_square: 0.0,
            // tau 1.5 s weighs the past like a 3 s window; correlation over 300 ms.
            a_loud: 1.0 - (-1.0 / (1.5 * sr)).exp(),
            e_lr: 0.0,
            e_l2: 0.0,
            e_r2: 0.0,
            a_corr: 1.0 - (-1.0 / (0.3 * sr)).exp(),
            hist: [[0.0; TP_TAPS]; 2],
            idx: 0,
            coeffs: interpolation_coeffs(),
            peak: 0.0,
            // The peak falls 20 dB per second after it was hit.
            peak_release: 10.0f32.powf(-1.0 / sr),
        }
    }

    pub fn reset(&mut self) {
        self.k.iter_mut().flatten().for_each(Biquad::clear);
        self.hist = [[0.0; TP_TAPS]; 2];
        (self.mean_square, self.e_lr, self.e_l2, self.e_r2, self.peak) = (0.0, 0.0, 0.0, 0.0, 0.0);
    }

    /// Feeds one stereo sample (give the same value twice for mono).
    #[inline]
    pub fn push(&mut self, l: f32, r: f32) {
        // Non-finite input would poison the filter state for good.
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        let kl = {
            let s = self.k[0][0].run(l);
            self.k[0][1].run(s)
        };
        let kr = {
            let s = self.k[1][0].run(r);
            self.k[1][1].run(s)
        };
        self.mean_square =
            flush(self.mean_square + self.a_loud * (0.5 * (kl * kl + kr * kr) - self.mean_square));
        self.e_lr = flush(self.e_lr + self.a_corr * (l * r - self.e_lr));
        self.e_l2 = flush(self.e_l2 + self.a_corr * (l * l - self.e_l2));
        self.e_r2 = flush(self.e_r2 + self.a_corr * (r * r - self.e_r2));

        self.idx = (self.idx + TP_TAPS - 1) % TP_TAPS;
        self.hist[0][self.idx] = l;
        self.hist[1][self.idx] = r;
        let mut candidate = l.abs().max(r.abs());
        for row in &self.coeffs {
            for hist in &self.hist {
                let mut v = 0.0;
                for (k, w) in row.iter().enumerate() {
                    v += w * hist[(self.idx + k) % TP_TAPS];
                }
                candidate = candidate.max(v.abs());
            }
        }
        self.peak = flush(candidate.max(self.peak * self.peak_release));
    }

    /// Short-term loudness in LUFS (estimate), FLOOR_DB for silence.
    pub fn lufs(&self) -> f32 {
        if self.mean_square <= 0.0 {
            return FLOOR_DB;
        }
        (-0.691 + 10.0 * (self.mean_square + EPS).log10()).max(FLOOR_DB)
    }

    /// True peak in dBTP (4x interpolated estimate), FLOOR_DB for silence.
    pub fn true_peak_db(&self) -> f32 {
        if self.peak <= 0.0 {
            FLOOR_DB
        } else {
            (20.0 * self.peak.log10()).max(FLOOR_DB)
        }
    }

    /// Stereo correlation -1..1 (0 for silence).
    pub fn correlation(&self) -> f32 {
        let den = (self.e_l2 * self.e_r2).sqrt();
        if den < EPS {
            0.0
        } else {
            (self.e_lr / den).clamp(-1.0, 1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sr: f32, seconds: f32, f: impl Fn(f32) -> (f32, f32)) -> Meter {
        let mut m = Meter::new(sr);
        for i in 0..(sr * seconds) as usize {
            let (l, r) = f(i as f32 / sr);
            m.push(l, r);
        }
        m
    }

    #[test]
    fn a_full_scale_1k_sine_reads_about_minus_3_lufs_and_0_dbtp_at_every_rate() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            let m = run(sr, 6.0, |t| {
                let x = (TAU * 997.0 * t).sin();
                (x, x)
            });
            // BS.1770: a 0 dBFS 1 kHz sine in both channels reads about -3.01 LUFS.
            assert!((m.lufs() + 3.0).abs() < 0.6, "{sr}: {}", m.lufs());
            assert!(m.true_peak_db().abs() < 0.5, "{sr}: {}", m.true_peak_db());
            assert!(m.correlation() > 0.99);
        }
    }

    #[test]
    fn inter_sample_peaks_read_above_the_sample_peak() {
        // A sine at fs/4 with a 45 degree phase: every sample sits at 0.707, the wave at 1.0.
        let sr = 48_000.0;
        let m = run(sr, 0.2, |t| {
            let x = (TAU * 12_000.0 * t + PI / 4.0).sin();
            (x, x)
        });
        assert!(m.true_peak_db() > -1.0, "{}", m.true_peak_db());
    }

    #[test]
    fn antiphase_is_negative_and_silence_and_bad_input_are_safe() {
        let m = run(48_000.0, 1.0, |t| {
            let x = (TAU * 220.0 * t).sin() * 0.5;
            (x, -x)
        });
        assert!(m.correlation() < -0.99);
        let mut quiet = Meter::new(48_000.0);
        for _ in 0..48_000 {
            quiet.push(0.0, 0.0);
        }
        assert_eq!(
            (quiet.lufs(), quiet.true_peak_db(), quiet.correlation()),
            (FLOOR_DB, FLOOR_DB, 0.0)
        );
        for x in [f32::NAN, f32::INFINITY, 1.0, -1.0] {
            quiet.push(x, x);
        }
        assert!(
            quiet.lufs().is_finite()
                && quiet.true_peak_db().is_finite()
                && quiet.correlation().is_finite()
        );
        // it decays back to silence without denormals hanging on
        for _ in 0..48_000 * 40 {
            quiet.push(0.0, 0.0);
        }
        assert_eq!(quiet.true_peak_db(), FLOOR_DB);
        quiet.reset();
        assert_eq!(quiet.lufs(), FLOOR_DB);
    }
}
