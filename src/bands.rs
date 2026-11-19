//! A bank of band-pass filters that measures how much energy a signal has in each of
//! `BANDS` log-spaced bands. No allocation after `new`, so `process` is safe on the audio thread.

pub const BANDS: usize = 24;
pub const LOW_HZ: f32 = 40.0;
pub const HIGH_HZ: f32 = 16_000.0;
/// Level reported for silence, in dB.
pub const FLOOR_DB: f32 = -100.0;

/// Centre frequency of band `i`.
pub fn center_hz(i: usize) -> f32 {
    LOW_HZ * (HIGH_HZ / LOW_HZ).powf(i as f32 / (BANDS - 1) as f32)
}

/// RBJ band-pass (0 dB peak), transposed direct form II.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn band_pass(hz: f32, q: f32, sample_rate: f32) -> Self {
        // Bands above Nyquist are parked just below it; they then read only what is there.
        let hz = hz.min(sample_rate * 0.45);
        let w = std::f32::consts::TAU * hz / sample_rate;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Biquad {
            b0: alpha / a0,
            b2: -alpha / a0,
            a1: -2.0 * w.cos() / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = -self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

pub struct Analyzer {
    filters: [Biquad; BANDS],
    /// Smoothed mean square per band.
    power: [f32; BANDS],
    /// One-pole smoothing coefficient for about 300 ms.
    smooth: f32,
}

impl Analyzer {
    pub fn new(sample_rate: f32) -> Self {
        // Neighbouring centres are a factor `step` apart; Q is set so the bands just meet.
        let step = (HIGH_HZ / LOW_HZ).powf(1.0 / (BANDS - 1) as f32);
        let q = step.sqrt() / (step - 1.0);
        let mut filters = [Biquad::default(); BANDS];
        for (i, f) in filters.iter_mut().enumerate() {
            *f = Biquad::band_pass(center_hz(i), q, sample_rate);
        }
        Analyzer {
            filters,
            power: [0.0; BANDS],
            smooth: (-1.0 / (0.3 * sample_rate)).exp(),
        }
    }

    pub fn reset(&mut self) {
        for f in self.filters.iter_mut() {
            f.z1 = 0.0;
            f.z2 = 0.0;
        }
        self.power = [0.0; BANDS];
    }

    /// Feeds one mono sample.
    #[inline]
    pub fn push(&mut self, x: f32) {
        // Non-finite input would poison the filter state for good.
        let x = if x.is_finite() { x } else { 0.0 };
        for (f, p) in self.filters.iter_mut().zip(self.power.iter_mut()) {
            let y = f.run(x);
            *p = *p * self.smooth + y * y * (1.0 - self.smooth);
            // Keep decaying state out of the denormal range (cargo test runs without FTZ).
            if *p < 1e-20 {
                *p = 0.0;
            }
            if f.z1.abs() < 1e-20 {
                f.z1 = 0.0;
            }
            if f.z2.abs() < 1e-20 {
                f.z2 = 0.0;
            }
        }
    }

    /// Band levels in dB (RMS, 0 dB = full-scale sine in the band).
    pub fn levels_db(&self) -> [f32; BANDS] {
        let mut out = [FLOOR_DB; BANDS];
        for (o, p) in out.iter_mut().zip(self.power.iter()) {
            if *p > 0.0 {
                // mean square of a full-scale sine is 0.5
                *o = (10.0 * (p * 2.0).log10()).max(FLOOR_DB);
            }
        }
        out
    }
}

/// One UDP datagram: `LAS2 <slot> <24 band levels in dB> <LUFS> <true peak dBTP> <correlation>`.
pub fn packet(slot: i32, levels: &[f32; BANDS], meters: [f32; 3], out: &mut String) {
    use std::fmt::Write;
    out.clear();
    let _ = write!(out, "LAS2 {slot}");
    for l in levels {
        let _ = write!(out, " {l:.1}");
    }
    let [lufs, peak, corr] = meters;
    let _ = write!(out, " {lufs:.1} {peak:.1} {corr:.2}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_sine(hz: f32, sr: f32, amp: f32, seconds: f32) -> [f32; BANDS] {
        let mut a = Analyzer::new(sr);
        let n = (sr * seconds) as usize;
        for i in 0..n {
            a.push(amp * (std::f32::consts::TAU * hz * i as f32 / sr).sin());
        }
        a.levels_db()
    }

    fn loudest(levels: &[f32; BANDS]) -> usize {
        (0..BANDS)
            .max_by(|&a, &b| levels[a].total_cmp(&levels[b]))
            .unwrap()
    }

    #[test]
    fn a_sine_lands_in_its_own_band_at_every_rate() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            for band in [0, 7, 12, 20] {
                let hz = center_hz(band);
                let levels = run_sine(hz, sr, 1.0, 1.5);
                assert_eq!(loudest(&levels), band, "{hz} Hz at {sr}");
                assert!((levels[band] - 0.0).abs() < 1.5, "{} dB", levels[band]);
                // two bands away is clearly lower
                if band + 2 < BANDS {
                    assert!(levels[band + 2] < levels[band] - 10.0);
                }
            }
        }
        // -20 dBFS reads about -20 dB
        let quiet = run_sine(center_hz(10), 48_000.0, 0.1, 1.5);
        assert!((quiet[10] + 20.0).abs() < 1.5, "{}", quiet[10]);
    }

    #[test]
    fn silence_reads_the_floor_and_bad_input_stays_finite() {
        let mut a = Analyzer::new(48_000.0);
        for _ in 0..48_000 {
            a.push(0.0);
        }
        assert!(a.levels_db().iter().all(|l| *l == FLOOR_DB));
        for x in [f32::NAN, f32::INFINITY, 1.0, -1.0] {
            a.push(x);
        }
        assert!(a.levels_db().iter().all(|l| l.is_finite()));
        // decays back to the floor without denormals hanging around
        for _ in 0..48_000 * 20 {
            a.push(0.0);
        }
        assert!(a.levels_db().iter().all(|l| *l == FLOOR_DB));
        a.reset();
        assert!(a.levels_db().iter().all(|l| *l == FLOOR_DB));
    }

    #[test]
    fn bands_cover_the_range_and_packets_parse() {
        assert!((center_hz(0) - LOW_HZ).abs() < 0.01);
        assert!((center_hz(BANDS - 1) - HIGH_HZ).abs() < 1.0);
        let mut s = String::with_capacity(256);
        let mut levels = [FLOOR_DB; BANDS];
        levels[3] = -12.25;
        packet(7, &levels, [-14.04, -0.96, 0.5], &mut s);
        let parts: Vec<&str> = s.split(' ').collect();
        assert_eq!(
            (parts[0], parts[1], parts.len()),
            ("LAS2", "7", 2 + BANDS + 3)
        );
        assert_eq!(parts[5], "-12.2");
        assert_eq!(parts[2 + BANDS..], ["-14.0", "-1.0", "0.50"]);
    }
}
