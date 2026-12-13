//! Places a source in front of the listener: left to right, and near to far.
//!
//! Panning moves a channel over to the other side rather than just turning it
//! down, so a microphone that only arrives on one channel can still be put
//! anywhere. A distant source is quieter and loses some treble. Centred and near,
//! audio passes untouched.

use std::f32::consts::FRAC_PI_2;

/// Level at the furthest point: -12 dB.
const FAR_GAIN: f32 = 0.25;
/// Treble filter coefficient at the furthest point (about 3.3 kHz); 1 = no filter.
const FAR_TREBLE: f32 = 0.35;
/// How fast settings are followed (per frame, ~5 ms), so moving never clicks.
const GLIDE: f32 = 0.004;

/// Left to left, left to right, right to left, right to right, treble.
type Mix = [f32; 5];

#[derive(Debug)]
pub struct Panner {
    target: Mix,
    now: Mix,
    /// Treble filter state per channel.
    last: [f32; 2],
}

impl Default for Panner {
    fn default() -> Self {
        let centred = mix(0.0, 0.0);
        Self { target: centred, now: centred, last: [0.0; 2] }
    }
}

impl Panner {
    /// `pan` is -1 (left) to 1 (right), `distance` 0 (near) to 1 (far).
    pub fn aim(&mut self, pan: f32, distance: f32) {
        let within = |x: f32, low: f32| if x.is_finite() { x.clamp(low, 1.0) } else { 0.0 };
        self.target = mix(within(pan, -1.0), within(distance, 0.0));
    }

    pub fn next(&mut self, [l, r]: [f32; 2]) -> [f32; 2] {
        for (now, target) in self.now.iter_mut().zip(self.target) {
            *now += (target - *now) * GLIDE;
        }
        let [ll, lr, rl, rr, treble] = self.now;
        let placed = [l * ll + r * rl, l * lr + r * rr];
        for (last, x) in self.last.iter_mut().zip(placed) {
            *last = if treble == 1.0 { x } else { *last + (x - *last) * treble };
        }
        self.last
    }
}

fn mix(pan: f32, distance: f32) -> Mix {
    let gain = 1.0 + (FAR_GAIN - 1.0) * distance;
    // The far side fades out while its sound moves over. Dividing keeps the near
    // side from getting louder (or clipping) when both channels carry the same thing.
    let (moved, left_behind) = (pan.abs() * FRAC_PI_2).sin_cos();
    let left_behind = if pan.abs() >= 1.0 { 0.0 } else { left_behind };
    let (away, over, stay) = (left_behind * gain, moved / (1.0 + moved) * gain, gain / (1.0 + moved));
    let treble = 1.0 + (FAR_TREBLE - 1.0) * distance;
    if pan >= 0.0 { [away, over, 0.0, stay, treble] } else { [stay, 0.0, over, away, treble] }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The output once it has settled, for a steady input.
    fn settled(pan: f32, distance: f32, input: [f32; 2]) -> [f32; 2] {
        let mut panner = Panner::default();
        panner.aim(pan, distance);
        (0..20_000).fold([0.0; 2], |_, _| panner.next(input))
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    #[test]
    fn centred_and_near_is_bit_exact() {
        let mut panner = Panner::default();
        panner.aim(0.0, 0.0);
        for i in 0..1000 {
            let x = (i as f32 * 0.37).sin();
            assert_eq!(panner.next([x, -0.3 * x]), [x, -0.3 * x]);
        }
    }

    #[test]
    fn pans_to_either_side_without_getting_louder() {
        assert!(close(settled(1.0, 0.0, [0.5, 0.5]), [0.0, 0.5]));
        assert!(close(settled(-1.0, 0.0, [0.5, 0.5]), [0.5, 0.0]));
        for pan in [-1.0, -0.6, -0.2, 0.1, 0.5, 0.9] {
            let [l, r] = settled(pan, 0.0, [1.0, 1.0]);
            assert!(l <= 1.001 && r <= 1.001, "{pan}: {l} {r}");
            assert_eq!(l > r, pan < 0.0);
        }
    }

    #[test]
    fn a_one_sided_microphone_can_go_to_the_other_side() {
        let [l, r] = settled(1.0, 0.0, [0.8, 0.0]);
        assert!(l.abs() < 1e-3 && r > 0.3, "{l} {r}");
    }

    #[test]
    fn distance_is_quieter_and_duller() {
        assert!(close(settled(0.0, 1.0, [0.8, 0.8]), [0.2, 0.2]));
        let mut panner = Panner::default();
        panner.aim(0.0, 1.0);
        let hiss = (0..20_000).map(|i| if i % 4 < 2 { 0.8 } else { -0.8 }).map(|x| panner.next([x, x])[0].abs());
        let hiss = hiss.skip(10_000).fold(0.0, f32::max);
        assert!(hiss < 0.1, "12 kHz drops more than the level does: {hiss}");
    }

    #[test]
    fn moving_is_smooth_and_bad_settings_are_survived() {
        let mut panner = Panner::default();
        let mut last = 0.5;
        for (pan, distance) in [(1.0, 0.0), (-1.0, 1.0), (0.0, 0.0), (f32::NAN, 9.0)] {
            panner.aim(pan, distance);
            for _ in 0..2_000 {
                let [l, r] = panner.next([0.5, 0.5]);
                assert!((l - last).abs() < 0.005 && r.is_finite(), "jumped from {last} to {l}");
                last = l;
            }
        }
    }
}
