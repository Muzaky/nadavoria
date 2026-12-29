//! Brings a song to the rate of the one before it, so that it goes on in the same sound output: closing one and
//! opening another is a gap of 0.2 s on a PC and more on a phone.

/// Zero crossings of the filter on each side, at the lower of the two rates.
const REACH: f64 = 16.0;
/// Where the filter begins to close, as a part of what the lower rate can hold.
const OPEN: f64 = 0.93;

/// Turns stereo at one rate into another.
pub struct Rate {
    /// For each place between two input frames, the weight of every frame around it.
    weights: Vec<f32>,
    taps: usize,
    /// So many frames out for so many in.
    out: usize,
    by: usize,
    /// Input that is still needed, and the place in it, in steps of a frame divided by `out`.
    kept: Vec<f32>,
    at: usize,
}

impl Rate {
    pub fn new(from: u32, to: u32) -> Rate {
        let common = (1..=from.min(to)).rev().find(|d| from % d == 0 && to % d == 0).unwrap_or(1);
        let (out, by) = ((to / common) as usize, (from / common) as usize);
        let cut = (to as f64 / from as f64).min(1.0) * OPEN;
        let half = (REACH / cut).ceil();
        let taps = 2 * half as usize;
        let mut weights = Vec::with_capacity(out * taps);
        for step in 0..out {
            let row: Vec<f64> = (0..taps)
                .map(|t| {
                    let x = t as f64 - (half - 1.0) - step as f64 / out as f64;
                    let turn = std::f64::consts::PI * x;
                    let wave = if x == 0.0 { 1.0 } else { (turn * cut).sin() / (turn * cut) };
                    // Blackman's window.
                    let w = turn / half;
                    wave * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
                })
                .collect();
            let sum: f64 = row.iter().sum();
            weights.extend(row.iter().map(|w| (w / sum) as f32));
        }
        // Silence before the first frame, so that it comes out first.
        Rate { weights, taps, out, by, kept: vec![0.0; (taps / 2 - 1) * 2], at: 0 }
    }

    /// Adds to `to` what `more` makes possible.
    pub fn turn(&mut self, more: &[f32], to: &mut Vec<f32>) {
        self.kept.extend_from_slice(more);
        let frames = self.kept.len() / 2;
        while self.at / self.out + self.taps <= frames {
            let (first, step) = (self.at / self.out, self.at % self.out);
            let (mut l, mut r) = (0.0, 0.0);
            let around = self.kept[first * 2..].as_chunks::<2>().0;
            for (w, f) in self.weights[step * self.taps..][..self.taps].iter().zip(around) {
                l += w * f[0];
                r += w * f[1];
            }
            to.extend([l, r]);
            self.at += self.by;
        }
        let used = (self.at / self.out).min(frames);
        self.kept.drain(..used * 2);
        self.at -= used * self.out;
    }

    /// Adds the end, which waited for what would follow.
    pub fn end(&mut self, to: &mut Vec<f32>) {
        self.turn(&vec![0.0; self.taps / 2 * 2], to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, rate: u32, frames: usize) -> Vec<f32> {
        let s = |i| (i as f64 * hz / rate as f64 * std::f64::consts::TAU).sin() as f32 * 0.5;
        (0..frames).flat_map(|i| [s(i), -s(i)]).collect()
    }

    fn turned(from: u32, to: u32, hz: f64, at_once: usize) -> Vec<f32> {
        let (mut r, mut out) = (Rate::new(from, to), vec![]);
        tone(hz, from, from as usize).chunks(at_once * 2).for_each(|c| r.turn(c, &mut out));
        r.end(&mut out);
        out
    }

    /// How far it is from the tone made at the new rate, leaving out the edges.
    fn wrong(from: u32, to: u32, hz: f64) -> f32 {
        let (got, want) = (turned(from, to, hz, 1024), tone(hz, to, to as usize));
        let off = |i: usize| (got[i] - want[i]).abs();
        (400..want.len() - 400).map(off).fold(0.0, f32::max)
    }

    #[test]
    fn a_tone_stays_the_same_tone_in_time() {
        for (from, to) in [(44100, 48000), (48000, 44100), (22050, 48000)] {
            for hz in [50.0, 1000.0, 8000.0] {
                assert!(wrong(from, to, hz) < 0.0005, "{from} to {to} at {hz} Hz: {}", wrong(from, to, hz));
            }
        }
        // All that is heard of music is still there.
        assert!(wrong(44100, 48000, 17000.0) < 0.005, "{}", wrong(44100, 48000, 17000.0));
    }

    #[test]
    fn it_lasts_as_long_and_the_pieces_do_not_matter() {
        let whole = turned(44100, 48000, 440.0, 44100);
        assert_eq!(whole.len(), 48000 * 2);
        assert_eq!(whole, turned(44100, 48000, 440.0, 7));
    }
}
