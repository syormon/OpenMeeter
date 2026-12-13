//! Low-latency pitch shifter for voice.
//!
//! The last few milliseconds are kept in a ring and read back at a different
//! speed, which changes the pitch. The read point then drifts towards (pitch up) or
//! away from (pitch down) the newest audio, so every so often it jumps by a few
//! periods of the voice and carries on. The jump is chosen where the waveform on
//! both sides matches best, and crossfaded, so a steady voice continues
//! seamlessly instead of warbling.
//!
//! While shifting, audio is 12 to 37 ms late; at 0 semitones it passes untouched
//! and undelayed. Nothing allocates after `new`.

use crate::ENGINE_SAMPLE_RATE;

/// Furthest shift either way, in semitones (an octave).
pub const MAX_PITCH_SEMITONES: f32 = 12.0;

/// History, in frames. A power of two, beyond the furthest the read point goes back.
const RING: usize = 4096;
/// Closest the read point gets to the newest audio before it jumps back: what a
/// crossfade consumes at double speed, plus the interpolator's reach.
const MIN_DELAY: usize = 600;
/// Jump lengths searched: 8 to 24 ms, which holds a whole number of periods of any
/// voice above 63 Hz.
const MIN_JUMP: usize = 384;
const MAX_JUMP: usize = 1152;
/// Length of waveform compared to find the best jump.
const MATCH: usize = 512;
/// Crossfade around a jump, and when the effect turns on or off (5 ms).
const FADE: usize = 256;
/// The match is first searched on every fourth sample, then refined.
const COARSE: usize = 4;
/// How fast the speed follows the control (per frame, ~10 ms).
const GLIDE: f32 = 0.002;

pub struct PitchShifter {
    ring: Box<[[f32; 2]; RING]>,
    /// Frames written so far; the newest is at `written - 1`.
    written: usize,
    /// How far the read point is behind `written`, in frames.
    delay: f64,
    /// The read point being faded out after a jump, and frames left of the fade.
    old: Option<(f64, usize)>,
    /// Playback speed, gliding to the wanted one.
    ratio: f32,
    /// Share of the shifted signal, 0 to `FADE`.
    wet: usize,
    filter: LowPass,
}

impl Default for PitchShifter {
    fn default() -> Self {
        Self::new()
    }
}

impl PitchShifter {
    pub fn new() -> Self {
        Self { ring: Box::new([[0.0; 2]; RING]), written: RING, delay: 0.0, old: None, ratio: 1.0, wet: 0, filter: LowPass::default() }
    }

    /// Shift interleaved stereo audio by `semitones`, in place.
    pub fn process(&mut self, buf: &mut [f32], semitones: f32) {
        let semitones = if semitones.is_finite() { semitones.clamp(-MAX_PITCH_SEMITONES, MAX_PITCH_SEMITONES) } else { 0.0 };
        let on = semitones != 0.0;
        let target = 2f32.powf(semitones / 12.0);
        if on && self.wet == 0 {
            // Start from the middle of the read point's range.
            self.delay = (MIN_DELAY + MAX_JUMP / 2) as f64;
            self.old = None;
            self.ratio = target;
        }
        // Reading faster folds the top of the spectrum back down unless it's removed first.
        self.filter.tune(if on { target } else { 1.0 });

        for frame in buf.as_chunks_mut::<2>().0 {
            let dry = *frame;
            self.ring[self.written % RING] = self.filter.next(dry);
            self.written += 1;
            if !on && self.wet == 0 {
                continue;
            }
            if on {
                self.ratio += (target - self.ratio) * GLIDE;
            }
            let shifted = self.next();
            self.wet = if on { (self.wet + 1).min(FADE) } else { self.wet - 1 };
            let wet = self.wet as f32 / FADE as f32;
            for (c, x) in frame.iter_mut().enumerate() {
                *x = dry[c] + (shifted[c] - dry[c]) * wet;
            }
        }
    }

    fn next(&mut self) -> [f32; 2] {
        let step = 1.0 - f64::from(self.ratio);
        if self.old.is_none() {
            let jump = if step < 0.0 && self.delay < MIN_DELAY as f64 {
                Some(self.best_jump(true))
            } else if step > 0.0 && self.delay > (MIN_DELAY + MAX_JUMP) as f64 {
                Some(-self.best_jump(false))
            } else {
                None
            };
            if let Some(jump) = jump {
                self.old = Some((self.delay, FADE));
                self.delay += jump;
            }
        }
        let mut out = self.read(self.delay);
        self.delay += step;
        if let Some((delay, left)) = self.old {
            let previous = self.read(delay);
            let fade = left as f32 / FADE as f32;
            for (o, p) in out.iter_mut().zip(previous) {
                *o += (p - *o) * fade;
            }
            self.old = (left > 1).then_some((delay + step, left - 1));
        }
        out
    }

    /// Both channels `delay` frames back, interpolated between samples (cubic).
    fn read(&self, delay: f64) -> [f32; 2] {
        let position = self.written as f64 - delay;
        let i = position.floor() as usize;
        let t = (position - i as f64) as f32;
        let at = |k: usize| self.ring[k % RING];
        let (a, b, c, d) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        std::array::from_fn(|ch| cubic([a[ch], b[ch], c[ch], d[ch]], t))
    }

    /// How many frames to jump (back or forward) so the waveform carries on best.
    fn best_jump(&self, back: bool) -> f64 {
        let from = self.written - self.delay.ceil() as usize;
        let mono = |k: usize| {
            let [l, r] = self.ring[k % RING];
            l + r
        };
        let score = |jump: usize, stride: usize| {
            let to = if back { from - jump } else { from + jump };
            let (mut product, mut energy) = (0f32, 1e-9f32);
            for k in (0..MATCH).step_by(stride) {
                let y = mono(to + k);
                product += mono(from + k) * y;
                energy += y * y;
            }
            product / energy.sqrt()
        };
        let best = |jumps: &mut dyn Iterator<Item = usize>, stride: usize| {
            jumps.map(|j| (j, score(j, stride))).fold((MIN_JUMP, f32::MIN), |best, x| if x.1 > best.1 { x } else { best }).0
        };
        let coarse = best(&mut (MIN_JUMP..=MAX_JUMP).step_by(COARSE), COARSE);
        let refined = coarse.saturating_sub(COARSE - 1).max(MIN_JUMP)..=(coarse + COARSE - 1).min(MAX_JUMP);
        let jump = best(&mut { refined }, 1);
        // Periods are rarely a whole number of frames: take the peak of the parabola
        // through the best match and its neighbours.
        let (before, peak, after) = (score(jump - 1, 1), score(jump, 1), score(jump + 1, 1));
        let curve = before - 2.0 * peak + after;
        let offset = if curve < 0.0 { (0.5 * (before - after) / curve).clamp(-0.5, 0.5) } else { 0.0 };
        jump as f64 + f64::from(offset)
    }
}

/// The value `t` (0 to 1) of the way from `b` to `c`, on a smooth curve through all four.
pub(crate) fn cubic([a, b, c, d]: [f32; 4], t: f32) -> f32 {
    b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)))
}

/// Fourth-order Butterworth low-pass (two biquads); passes everything until tuned.
struct LowPass {
    ratio: f32,
    /// b0 (= b2 = b1 / 2), a1, a2 per section.
    sections: Option<[[f32; 3]; 2]>,
    state: [[[f32; 2]; 2]; 2],
}

impl Default for LowPass {
    fn default() -> Self {
        Self { ratio: 1.0, sections: None, state: Default::default() }
    }
}

impl LowPass {
    /// Keep only what stays below the top of the spectrum when played `ratio` times faster.
    fn tune(&mut self, ratio: f32) {
        if ratio == self.ratio {
            return;
        }
        self.ratio = ratio;
        if ratio <= 1.0 {
            self.sections = None;
            self.state = Default::default();
            return;
        }
        let rate = ENGINE_SAMPLE_RATE as f32;
        let w = std::f32::consts::TAU * (0.42 * rate / ratio) / rate;
        self.sections = Some([0.541_196_1, 1.306_563].map(|q| {
            let alpha = w.sin() / (2.0 * q);
            let a0 = 1.0 + alpha;
            [(1.0 - w.cos()) / 2.0 / a0, -2.0 * w.cos() / a0, (1.0 - alpha) / a0]
        }));
    }

    fn next(&mut self, mut frame: [f32; 2]) -> [f32; 2] {
        let Some(sections) = &self.sections else { return frame };
        for ([b, a1, a2], state) in sections.iter().zip(&mut self.state) {
            for (x, s) in frame.iter_mut().zip(state) {
                let y = b * *x + s[0];
                s[0] = 2.0 * b * *x - a1 * y + s[1];
                s[1] = b * *x - a2 * y;
                *x = y;
            }
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: f32 = ENGINE_SAMPLE_RATE as f32;

    /// Stereo, with the right channel at half level.
    fn tone(hz: f32, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [1.0, 0.5].map(|a| 0.5 * a * (TAU * hz * i as f32 / RATE).sin())).collect()
    }

    /// Run in odd-sized blocks, as devices deliver.
    fn shift(audio: &[f32], semitones: f32) -> Vec<f32> {
        let mut shifter = PitchShifter::new();
        let mut out = audio.to_vec();
        for block in out.chunks_mut(441 * 2) {
            shifter.process(block, semitones);
        }
        out
    }

    fn left(audio: &[f32]) -> Vec<f32> {
        audio.as_chunks::<2>().0.iter().map(|f| f[0]).collect()
    }

    /// Share of the power of `x` that is at `hz` (1 = a pure tone there).
    fn purity(x: &[f32], hz: f32) -> f32 {
        let (mut re, mut im, mut power) = (0f64, 0f64, 0f64);
        for (i, &x) in x.iter().enumerate() {
            let phase = f64::from(TAU) * f64::from(hz) * i as f64 / f64::from(RATE);
            re += f64::from(x) * phase.cos();
            im += f64::from(x) * phase.sin();
            power += f64::from(x * x);
        }
        (2.0 * (re * re + im * im) / (x.len() as f64 * power)) as f32
    }

    #[test]
    fn zero_is_bit_exact() {
        let audio = tone(220.0, 10_000);
        assert_eq!(shift(&audio, 0.0), audio);
    }

    #[test]
    fn tones_move_by_the_semitones_asked_for() {
        for hz in [90.0, 137.0, 220.0, 431.0] {
            for semitones in [-12.0, -7.0, -1.0, 1.0, 5.0, 12.0] {
                let out = left(&shift(&tone(hz, 96_000), semitones));
                let settled = &out[24_000..];
                let wanted = hz * 2f32.powf(semitones / 12.0);
                let purity = purity(settled, wanted);
                assert!(purity > 0.95, "{hz} Hz by {semitones}: only {purity:.3} of the sound is at {wanted:.0} Hz");
                let rms = (settled.iter().map(|x| x * x).sum::<f32>() / settled.len() as f32).sqrt();
                assert!((rms / 0.3536 - 1.0).abs() < 0.1, "{hz} Hz by {semitones}: level changed to {rms}");
            }
        }
    }

    #[test]
    fn turning_it_on_moving_it_and_turning_it_off_never_clicks() {
        let mut shifter = PitchShifter::new();
        let mut audio = tone(200.0, 96_000);
        let settings = [0.0, 4.0, 12.0, -12.0, -3.0, 0.0, 7.0, 0.0];
        let count = audio.len() / 2 / 480;
        for (i, block) in audio.chunks_mut(480 * 2).enumerate() {
            shifter.process(block, settings[i * settings.len() / count]);
        }
        // The steepest an octave-up 400 Hz tone at this level gets is 0.026 a sample.
        let steepest = left(&audio).windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(steepest < 0.04, "a jump of {steepest} between samples");
    }

    #[test]
    fn stereo_balance_is_kept() {
        let out = shift(&tone(180.0, 24_000), 5.0);
        for frame in out.as_chunks::<2>().0 {
            assert!((frame[0] * 0.5 - frame[1]).abs() < 1e-4);
        }
    }

    #[test]
    fn noise_silence_and_bad_settings_are_survived() {
        let mut seed = 1u32;
        let mut noise: Vec<f32> = (0..96_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                seed as f32 / u32::MAX as f32 - 0.5
            })
            .collect();
        noise[40_000..60_000].fill(0.0);
        for semitones in [-12.0, 12.0, 99.0, f32::NAN] {
            assert!(shift(&noise, semitones).iter().all(|x| x.is_finite() && x.abs() < 2.0), "{semitones}");
        }
    }
}
