//! Plays a song a little faster or slower without changing its pitch: it goes on as it is, and from time to time a few
//! milliseconds are left out or heard twice, where the sound is most like itself.

/// How far it may be from its place before it is moved, how much further is searched, and how long both ends of a cut
/// are heard together, in seconds.
const SLACK: f64 = 0.006;
const REACH: f64 = 0.008;
const FADE: f64 = 0.010;
/// How often it is looked at.
const BLOCK: f64 = 0.020;

/// How fast a song begins, for how many frames, and how many it takes to its own speed.
#[derive(Clone, Copy)]
pub struct Ease {
    pub speed: f64,
    pub hold: f64,
    pub over: f64,
}

impl Ease {
    fn at(&self, frame: f64) -> f64 {
        let back = ((frame - self.hold) / self.over).clamp(0.0, 1.0);
        self.speed + (1.0 - self.speed) * back
    }
}

pub struct Stretch {
    ease: Ease,
    /// Frames that came out.
    done: f64,
    /// Input that is still needed; `at` is the frame that comes next, and `ahead` how far that is before its place.
    kept: Vec<f32>,
    at: usize,
    ahead: f64,
    slack: f64,
    reach: usize,
    fade: usize,
    block: usize,
}

impl Stretch {
    pub fn new(rate: u32, ease: Ease) -> Stretch {
        let frames = |s: f64| (s * rate as f64) as usize;
        Stretch {
            ease,
            done: 0.0,
            kept: vec![],
            at: 0,
            ahead: 0.0,
            slack: SLACK * rate as f64,
            reach: frames(REACH),
            fade: frames(FADE),
            block: frames(BLOCK),
        }
    }

    /// Adds to `to` what `more` makes possible.
    pub fn turn(&mut self, more: &[f32], to: &mut Vec<f32>) {
        self.kept.extend_from_slice(more);
        // A move is no longer than this either way.
        let most = self.slack as usize + self.block + self.reach;
        while self.done < self.ease.hold + self.ease.over {
            if self.at + most + self.block + self.fade > self.kept.len() / 2 {
                self.forget(most);
                return;
            }
            let from = self.at;
            if self.ahead.abs() > self.slack {
                self.at = self.like(from, -self.ahead);
                self.ahead += self.at as f64 - from as f64;
            }
            for i in 0..self.fade {
                let part = i as f32 / self.fade as f32;
                for side in 0..2 {
                    let (a, b) = (self.kept[(from + i) * 2 + side], self.kept[(self.at + i) * 2 + side]);
                    to.push(a + (b - a) * part);
                }
            }
            to.extend_from_slice(&self.kept[(self.at + self.fade) * 2..(self.at + self.block) * 2]);
            self.at += self.block;
            self.ahead += self.block as f64 * (1.0 - self.ease.at(self.done + self.block as f64 / 2.0));
            self.done += self.block as f64;
        }
        to.extend_from_slice(&self.kept[self.at * 2..]);
        self.kept.clear();
        self.at = 0;
    }

    /// Adds the end, which waited for what would follow.
    pub fn end(&mut self, to: &mut Vec<f32>) {
        to.extend_from_slice(&self.kept[self.at * 2..]);
        self.kept.clear();
        self.at = 0;
    }

    fn forget(&mut self, most: usize) {
        let old = self.at.saturating_sub(most);
        self.kept.drain(..old * 2);
        self.at -= old;
    }

    /// The frame about `by` from `from` whose sound goes on most like the one there.
    fn like(&self, from: usize, by: f64) -> usize {
        let near = (from as f64 + by).max(0.0) as usize;
        // Every third frame tells enough.
        let other = |f: usize| {
            let (a, b) = (self.kept[f * 2..].as_chunks::<2>().0, self.kept[from * 2..].as_chunks::<2>().0);
            let both = a.iter().zip(b).take(self.fade).step_by(3);
            both.map(|(a, b)| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sum::<f32>()
        };
        let places = near.saturating_sub(self.reach)..=near + self.reach;
        places.min_by(|a, b| other(*a).total_cmp(&other(*b))).unwrap_or(near)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 48000;

    fn stretched(speed: f64, sound: &[f32], at_once: usize) -> Vec<f32> {
        let ease = Ease { speed, hold: 2.0 * RATE as f64, over: RATE as f64 };
        let (mut s, mut out) = (Stretch::new(RATE as u32, ease), vec![]);
        sound.chunks(at_once * 2).for_each(|c| s.turn(c, &mut out));
        s.end(&mut out);
        out
    }

    #[test]
    fn it_is_faster_and_its_pitch_stays() {
        let s = |i: usize| (i as f64 * 440.0 / RATE as f64 * std::f64::consts::TAU).sin() as f32 * 0.5;
        let sound: Vec<f32> = (0..RATE * 5).flat_map(|i| [s(i), -s(i)]).collect();
        for speed in [0.93, 0.98, 1.02, 1.07] {
            let out = stretched(speed, &sound, 960);
            // 2 s at that speed, and 1 s on its way back.
            let less = (speed - 1.0) * 2.5;
            let long = out.len() as f64 / 2.0 / RATE as f64;
            assert!((long - 5.0 + less).abs() < 0.015, "{speed}: {long} s");
            let left: Vec<f32> = out.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
            let turns = left[..RATE * 2].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            assert!(turns.abs_diff(880) <= 2, "{speed}: {turns} waves in 2 s");
            // Every cut meets the wave.
            let quiet = left[..RATE * 4].chunks(120).map(|c| c.iter().fold(0f32, |m, s| m.max(s.abs())));
            assert!(quiet.fold(1.0, f32::min) > 0.42, "{speed}");
            assert!(out.as_chunks::<2>().0.iter().all(|f| (f[0] + f[1]).abs() < 1e-6));
        }
    }

    #[test]
    fn the_beats_come_faster_and_afterwards_it_is_the_song_itself() {
        let mut noise = 1u32;
        let sound: Vec<f32> = (0..RATE * 6)
            .flat_map(|i| {
                noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                let loud = (-((i % (RATE / 2)) as f64 / 1500.0)).exp();
                [(loud * (noise as f64 / u32::MAX as f64 - 0.5)) as f32; 2]
            })
            .collect();
        let out = stretched(1.05, &sound, 960);
        assert_eq!(out, stretched(1.05, &sound, 311));
        for beat in 1..4 {
            let due = (beat as f64 * 0.5 / 1.05 * RATE as f64) as usize;
            let hit = (due - 2400..due + 2400).find(|i| out[i * 2].abs() > 0.2).unwrap();
            assert!(hit.abs_diff(due) < 800, "beat {beat} at {hit}, not {due}");
        }
        assert_eq!(out[out.len() - RATE * 2..], sound[sound.len() - RATE * 2..]);
    }
}
