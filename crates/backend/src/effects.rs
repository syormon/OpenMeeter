//! The voice effects of a source: tone and echo (the Intellipan VOICE panel) and
//! modulation (its MODULATION panel). Pitch and position have modules of their own.
//!
//! Every setting glides, so moving a control never clicks, and with everything at
//! its default audio passes bit for bit. Nothing allocates after `default`.

use std::f32::consts::{FRAC_PI_2, TAU};

use crate::ENGINE_SAMPLE_RATE;
use crate::pitch::cubic;

const RATE: f32 = ENGINE_SAMPLE_RATE as f32;
/// How fast levels follow their setting (per frame, ~5 ms).
const GLIDE: f32 = 0.004;
/// Delay times follow more slowly (~40 ms): moving one quickly is heard as a chirp.
const DELAY_GLIDE: f32 = 0.0005;

/// What is done to a source before its fader and after it. All zero is untouched.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Effects {
    /// Voice pitch shift in semitones.
    pub pitch: f32,
    /// Tone, -1 (low) to 1 (high).
    pub tone: f32,
    /// 0 to 1: more brightness up to halfway, then echo on top.
    pub color: f32,
    /// Which modulation effect and how fast, 0 to 1; see [`modulation_at`].
    pub modulation: f32,
    /// How much modulation, 0 (off) to 1.
    pub modulation_depth: f32,
    /// Where it is in front of the listener, -1 (left) to 1 (right).
    pub pan: f32,
    /// How far away it is, 0 (near) to 1 (quieter and duller).
    pub distance: f32,
}

/// `x` within range, and 0 if it isn't a number.
fn clean(x: f32, low: f32) -> f32 {
    if x.is_finite() { x.clamp(low, 1.0) } else { 0.0 }
}

fn decibels(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// One-pole low-pass coefficient for a cutoff.
fn one_pole(hz: f32) -> f32 {
    1.0 - (-TAU * hz / RATE).exp()
}

/// Move `now` towards `target`, arriving exactly.
fn glide(now: &mut f32, target: f32, speed: f32) {
    *now += (target - *now) * speed;
    if (target - *now).abs() < 1e-5 {
        *now = target;
    }
}

// ---- tone and echo ----

const TONE_HZ: f32 = 700.0;
const BRIGHT_HZ: f32 = 3000.0;
const BRIGHT_DB: f32 = 9.0;
/// 220 ms.
const ECHO_FRAMES: usize = ENGINE_SAMPLE_RATE as usize * 22 / 100;
const ECHO_LEVEL: f32 = 0.5;
/// Share of each echo that feeds the next.
const ECHO_REPEAT: f32 = 0.4;
/// Echoes lose treble each time round.
const ECHO_TREBLE: f32 = 0.5;

/// Tone, brightness and echo.
pub struct Color {
    /// Gain changes (gain - 1) of lows, highs and brightness, and the echo send.
    now: [f32; 4],
    tone_pole: f32,
    bright_pole: f32,
    /// Per channel: low-pass state for tone, brightness and the echo.
    low: [f32; 2],
    dull: [f32; 2],
    damp: [f32; 2],
    echo: Vec<[f32; 2]>,
    at: usize,
}

impl Default for Color {
    fn default() -> Self {
        Self {
            now: [0.0; 4],
            tone_pole: one_pole(TONE_HZ),
            bright_pole: one_pole(BRIGHT_HZ),
            low: [0.0; 2],
            dull: [0.0; 2],
            damp: [0.0; 2],
            echo: vec![[0.0; 2]; ECHO_FRAMES],
            at: 0,
        }
    }
}

impl Color {
    pub fn process(&mut self, buf: &mut [f32], tone: f32, color: f32) {
        let (tone, color) = (clean(tone, -1.0), clean(color, 0.0));
        // Towards one end, that end is lifted and the other is cut further.
        let (low, high) = if tone < 0.0 { (-6.0 * tone, 10.0 * tone) } else { (-12.0 * tone, 6.0 * tone) };
        let bright = (color * 2.0).min(1.0) * BRIGHT_DB;
        // The send is what's turned down, so echoes already sounding die away naturally.
        let echo = (color * 2.0 - 1.0).max(0.0) * ECHO_LEVEL;
        let target = [decibels(low) - 1.0, decibels(high) - 1.0, decibels(bright) - 1.0, echo];

        for frame in buf.as_chunks_mut::<2>().0 {
            for (now, target) in self.now.iter_mut().zip(target) {
                glide(now, target, GLIDE);
            }
            let [low_gain, high_gain, bright_gain, send] = self.now;
            let echo = &mut self.echo[self.at];
            for (c, x) in frame.iter_mut().enumerate() {
                self.low[c] += (*x - self.low[c]) * self.tone_pole;
                let toned = *x + self.low[c] * low_gain + (*x - self.low[c]) * high_gain;
                self.dull[c] += (toned - self.dull[c]) * self.bright_pole;
                let bright = toned + (toned - self.dull[c]) * bright_gain;
                let heard = echo[c];
                self.damp[c] += (heard - self.damp[c]) * ECHO_TREBLE;
                echo[c] = bright * send + self.damp[c] * ECHO_REPEAT;
                // Let the tail end rather than shrink for ever (tiny numbers are slow).
                if echo[c].abs() < 1e-7 {
                    echo[c] = 0.0;
                }
                *x = bright + heard;
            }
            self.at = (self.at + 1) % ECHO_FRAMES;
        }
    }
}

// ---- modulation ----

/// The modulation effects, left to right.
pub const MODULATIONS: [&str; 4] = ["chorus", "flanger", "wobble", "robot"];

/// The effect at `x` (0 to 1, an equal share each) as an index into [`MODULATIONS`],
/// and how far across its share `x` is.
pub fn modulation_at(x: f32) -> (usize, f32) {
    let place = clean(x, 0.0) * MODULATIONS.len() as f32;
    let index = (place as usize).min(MODULATIONS.len() - 1);
    (index, place - index as f32)
}

/// A power of two, beyond the longest delay used (22 ms).
const LINE: usize = 2048;

/// Settings of the swept delay line (chorus, flanger, wobble) and the ring
/// modulator (robot).
#[derive(Debug, Clone, Copy)]
struct Sweep {
    /// Delay in the middle of the sweep and how far it goes either side, in frames.
    delay: f32,
    reach: f32,
    feedback: f32,
    dry: f32,
    wet: f32,
    ring: f32,
    /// How far the right channel's sweep runs ahead of the left's, in radians.
    spread: f32,
}

pub struct Modulation {
    line: Box<[[f32; 2]; LINE]>,
    written: usize,
    now: Sweep,
    /// Phase of the sweep and of the robot's carrier, in radians.
    sweep: f32,
    carrier: f32,
}

impl Default for Modulation {
    fn default() -> Self {
        let now = Sweep { delay: 240.0, reach: 0.0, feedback: 0.0, dry: 1.0, wet: 0.0, ring: 0.0, spread: 0.0 };
        Self { line: Box::new([[0.0; 2]; LINE]), written: LINE, now, sweep: 0.0, carrier: 0.0 }
    }
}

impl Modulation {
    pub fn process(&mut self, buf: &mut [f32], place: f32, depth: f32) {
        let depth = clean(depth, 0.0);
        let (effect, across) = modulation_at(place);
        // Half to double speed across each effect's share of the pad.
        let speed = 2f32.powf(across * 2.0 - 1.0);
        let ms = RATE / 1000.0;
        let off = Sweep { feedback: 0.0, dry: 1.0, wet: 0.0, ring: 0.0, ..self.now };
        let (target, hz) = match effect {
            _ if depth == 0.0 => (off, 1.0),
            0 => {
                let (dry, wet) = (1.0 - 0.45 * depth, 0.45 * depth);
                (Sweep { delay: 18.0 * ms, reach: 4.0 * ms * depth, dry, wet, spread: FRAC_PI_2, ..off }, 0.8)
            }
            1 => {
                let (dry, wet, feedback) = (1.0 - 0.5 * depth, 0.5 * depth, 0.5 * depth);
                (Sweep { delay: 3.0 * ms, reach: 2.5 * ms, feedback, dry, wet, ring: 0.0, spread: FRAC_PI_2 }, 0.3)
            }
            // All delayed, none direct: the pitch itself sways.
            2 => (Sweep { delay: 5.0 * ms, reach: 1.5 * ms * depth, dry: 0.0, wet: 1.0, spread: 0.0, ..off }, 5.0),
            _ => (Sweep { ring: depth, ..off }, 1.0),
        };
        if self.now.wet == 0.0 {
            // Nothing of the line is heard yet, so its delay can be set at once.
            (self.now.delay, self.now.reach, self.now.spread) = (target.delay, target.reach, target.spread);
        }
        let sweep_step = TAU * hz * speed / RATE;
        let carrier_step = TAU * 60.0 * speed / RATE;

        for frame in buf.as_chunks_mut::<2>().0 {
            let now = &mut self.now;
            for (now, target, speed) in [
                (&mut now.delay, target.delay, DELAY_GLIDE),
                (&mut now.reach, target.reach, DELAY_GLIDE),
                (&mut now.spread, target.spread, DELAY_GLIDE),
                (&mut now.feedback, target.feedback, GLIDE),
                (&mut now.dry, target.dry, GLIDE),
                (&mut now.wet, target.wet, GLIDE),
                (&mut now.ring, target.ring, GLIDE),
            ] {
                glide(now, target, speed);
            }
            let now = self.now;
            if now.wet == 0.0 && now.ring == 0.0 && now.dry == 1.0 {
                // Off: just keep the line current for when it comes on.
                self.line[self.written % LINE] = *frame;
                self.written += 1;
                continue;
            }
            self.sweep = (self.sweep + sweep_step) % TAU;
            self.carrier = (self.carrier + carrier_step) % TAU;
            let ring = 1.0 - now.ring + now.ring * self.carrier.cos();
            let mut stored = [0.0; 2];
            for (c, x) in frame.iter_mut().enumerate() {
                let delayed = self.read(c, now.delay + now.reach * (self.sweep + now.spread * c as f32).sin());
                stored[c] = *x + delayed * now.feedback;
                if stored[c].abs() < 1e-15 {
                    stored[c] = 0.0;
                }
                *x = (*x * now.dry + delayed * now.wet) * ring;
            }
            self.line[self.written % LINE] = stored;
            self.written += 1;
        }
    }

    /// Channel `c`, `delay` frames back, between samples.
    fn read(&self, c: usize, delay: f32) -> f32 {
        let whole = delay.ceil();
        let i = self.written - whole as usize;
        let at = |k: usize| self.line[k % LINE][c];
        cubic([at(i - 1), at(i), at(i + 1), at(i + 2)], whole - delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [0.4 * (TAU * hz * i as f32 / RATE).sin(); 2]).collect()
    }

    fn colored(mut audio: Vec<f32>, tone: f32, color: f32) -> Vec<f32> {
        let mut fx = Color::default();
        audio.chunks_mut(441 * 2).for_each(|block| fx.process(block, tone, color));
        audio
    }

    fn modulated(mut audio: Vec<f32>, place: f32, depth: f32) -> Vec<f32> {
        let mut fx = Modulation::default();
        audio.chunks_mut(441 * 2).for_each(|block| fx.process(block, place, depth));
        audio
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Level change in dB that a steady tone settles to.
    fn change(hz: f32, tone_setting: f32, color: f32) -> f32 {
        let audio = tone(hz, 24_000);
        let out = colored(audio.clone(), tone_setting, color);
        20.0 * (rms(&out[24_000..]) / rms(&audio[24_000..])).log10()
    }

    #[test]
    fn untouched_settings_are_bit_exact() {
        let audio = tone(333.0, 30_000);
        assert_eq!(colored(audio.clone(), 0.0, 0.0), audio);
        for place in [0.0, 0.3, 0.5, 1.0] {
            assert_eq!(modulated(audio.clone(), place, 0.0), audio);
        }
    }

    #[test]
    fn tone_leans_low_or_high() {
        assert!(change(100.0, -1.0, 0.0) > 4.0 && change(6000.0, -1.0, 0.0) < -6.0);
        assert!(change(100.0, 1.0, 0.0) < -7.0 && change(6000.0, 1.0, 0.0) > 4.0);
    }

    #[test]
    fn brightness_lifts_the_treble_only() {
        assert!(change(10_000.0, 0.0, 0.5) > 7.0);
        assert!(change(150.0, 0.0, 0.5).abs() < 0.5);
    }

    #[test]
    fn echo_repeats_dies_away_and_stays_out_of_the_lower_half() {
        let mut click = vec![0.0; 48_000 * 2 * 4];
        // After the controls have settled.
        click[9_600..9_610].fill(0.5);
        let heard_at = |audio: &[f32], n: usize| {
            let at = 9_600 + n * ECHO_FRAMES * 2;
            audio[at - 20..at + 60].iter().fold(0f32, |m, x| m.max(x.abs()))
        };
        let out = colored(click.clone(), 0.0, 1.0);
        let (first, second) = (heard_at(&out, 1), heard_at(&out, 2));
        assert!(first > 0.1 && second > 0.01 && second < first, "{first} {second}");
        assert!(rms(&out[out.len() - 2000..]) < 1e-6, "the tail ends");
        assert!(heard_at(&colored(click, 0.0, 0.5), 1) < 1e-6);
    }

    #[test]
    fn the_pad_is_shared_equally_between_the_effects() {
        let names = [0.0, 0.2, 0.3, 0.6, 0.8, 1.0].map(|x| MODULATIONS[modulation_at(x).0]);
        assert_eq!(names, ["chorus", "chorus", "flanger", "wobble", "robot", "robot"]);
    }

    #[test]
    fn every_modulation_is_heard_at_a_sane_level() {
        let audio = tone(440.0, 96_000);
        for place in [0.1, 0.35, 0.6, 0.9] {
            let out = modulated(audio.clone(), place, 1.0);
            let difference: Vec<f32> = out.iter().zip(&audio).map(|(a, b)| a - b).collect();
            assert!(rms(&difference) > 0.05, "{place} does something");
            let level = rms(&out) / rms(&audio);
            assert!((0.4..1.3).contains(&level), "{place}: level {level}");
        }
    }

    #[test]
    fn robot_replaces_the_note_with_its_sidebands() {
        let out = modulated(tone(600.0, 96_000), 0.875, 1.0);
        let at = |hz: f32| {
            let (re, im) = out.as_chunks::<2>().0[48_000..].iter().enumerate().fold((0f64, 0f64), |(re, im), (i, f)| {
                let phase = f64::from(TAU) * f64::from(hz) * i as f64 / f64::from(RATE);
                (re + f64::from(f[0]) * phase.cos(), im + f64::from(f[0]) * phase.sin())
            });
            (re.hypot(im) / 24_000.0) as f32
        };
        assert!(at(540.0) > 0.15 && at(660.0) > 0.15 && at(600.0) < 0.01);
    }

    #[test]
    fn moving_the_handles_never_clicks() {
        let (mut color, mut modulation) = (Color::default(), Modulation::default());
        let mut audio = tone(200.0, 192_000);
        let path = [(0.0, 0.0), (1.0, 0.2), (-1.0, 0.8), (0.1, 1.0), (0.3, 0.0), (0.9, 1.0), (0.4, 1.0), (0.6, 0.7), (0.0, 0.0)];
        let count = audio.len() / 960;
        for (i, block) in audio.chunks_mut(960).enumerate() {
            let (x, y) = path[i * path.len() / count];
            color.process(block, x, y * 0.5);
            modulation.process(block, x, y);
        }
        // The tone itself moves 0.01 a sample; boosted and swept it is still far below a click.
        let steepest = audio.as_chunks::<2>().0.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max);
        assert!(steepest < 0.06, "a jump of {steepest} between samples");
    }

    #[test]
    fn bad_settings_are_survived() {
        for bad in [f32::NAN, f32::INFINITY, -7.0, 99.0] {
            assert!(colored(tone(200.0, 24_000), bad, bad).iter().all(|x| x.is_finite() && x.abs() < 4.0));
            assert!(modulated(tone(200.0, 24_000), bad, bad).iter().all(|x| x.is_finite() && x.abs() < 4.0));
        }
    }
}
