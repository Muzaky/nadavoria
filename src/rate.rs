//! Brings a song to the rate of the one before it, so that it goes on in the same sound output: closing one and
//! opening another is a gap of 0.2 s on a PC and more on a phone.

/// Zero crossings of the filter on each side, at the lower of the two rates.
const REACH: f64 = 16.0;
/// Where the filter begins to close, as a part of what the lower rate can hold.
const OPEN: f64 = 0.93;

/// The filter is worked out for this many places between two frames; between those it is as good as straight.
const PLACES: usize = 256;
/// One frame, as `Rate::at` counts: whole numbers, so that nothing adds up over a long song.
const FRAME: u64 = 1 << 32;

/// Turns stereo at one rate into another.
pub struct Rate {
    /// For each place, the weight of every frame around it.
    weights: Vec<f32>,
    taps: usize,
    /// How far on each frame out is, at the song's own speed.
    step: u64,
    ease: Ease,
    /// Frames that came out while it was not yet at its own speed.
    eased: f64,
    /// Input that is still needed, and the place in it.
    kept: Vec<f32>,
    at: u64,
}

/// A song that begins at another speed: how fast, for how many frames, and how many it takes to its own.
#[derive(Clone, Copy)]
pub struct Ease {
    pub speed: f64,
    pub hold: f64,
    pub over: f64,
}

impl Rate {
    pub fn new(from: u32, to: u32) -> Rate {
        Rate::easing(from, to, Ease { speed: 1.0, hold: 0.0, over: 0.0 })
    }

    pub fn easing(from: u32, to: u32, ease: Ease) -> Rate {
        let cut = (to as f64 / from as f64 / ease.speed.max(1.0)).min(1.0) * OPEN;
        let half = (REACH / cut).ceil();
        let taps = 2 * half as usize;
        let mut weights = Vec::with_capacity((PLACES + 1) * taps);
        for place in 0..=PLACES {
            let row: Vec<f64> = (0..taps)
                .map(|t| {
                    let x = t as f64 - (half - 1.0) - place as f64 / PLACES as f64;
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
        let kept = vec![0.0; (taps / 2 - 1) * 2];
        Rate { weights, taps, step: (from as u64 * FRAME).div_ceil(to as u64), ease, eased: 0.0, kept, at: 0 }
    }

    fn step(&mut self) -> u64 {
        let Ease { speed, hold, over } = self.ease;
        if self.eased >= hold + over {
            return self.step;
        }
        let back = ((self.eased - hold) / over).max(0.0);
        self.eased += 1.0;
        (self.step as f64 * (speed + (1.0 - speed) * back)) as u64
    }

    /// Adds to `to` what `more` makes possible.
    pub fn turn(&mut self, more: &[f32], to: &mut Vec<f32>) {
        self.kept.extend_from_slice(more);
        let frames = self.kept.len() / 2;
        while (self.at / FRAME) as usize + self.taps <= frames {
            let place = (self.at % FRAME) as f64 / FRAME as f64 * PLACES as f64;
            let part = place.fract() as f32;
            let (a, b) = self.weights[place as usize * self.taps..][..self.taps * 2].split_at(self.taps);
            let around = self.kept[(self.at / FRAME) as usize * 2..].as_chunks::<2>().0;
            let (mut l, mut r) = (0.0, 0.0);
            for ((a, b), f) in a.iter().zip(b).zip(around) {
                let w = a + (b - a) * part;
                l += w * f[0];
                r += w * f[1];
            }
            to.extend([l, r]);
            self.at += self.step();
        }
        let used = ((self.at / FRAME) as usize).min(frames);
        self.kept.drain(..used * 2);
        self.at -= used as u64 * FRAME;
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

    #[test]
    fn a_song_eases_into_its_own_speed() {
        // 2 % faster for a second, then a second of coming back.
        let ease = Ease { speed: 1.02, hold: 48000.0, over: 48000.0 };
        let (mut r, mut out) = (Rate::easing(48000, 48000, ease), vec![]);
        r.turn(&tone(440.0, 48000, 48000 * 4), &mut out);
        r.end(&mut out);
        // It is 1.5 times 2 % of a second ahead, and stays so.
        assert_eq!(out.len() / 2, 48000 * 4 - 1440);
        let own = tone(440.0, 48000, 48000 * 4);
        for i in [100_000, 150_001] {
            assert!((out[i * 2] - own[(i + 1440) * 2]).abs() < 0.002, "at {i}");
        }
    }
}
