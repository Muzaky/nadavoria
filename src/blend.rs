//! Where one song may go over into the next so that their beats meet: finds the tempo and the beats at the end of
//! one and at the start of the other, from no more than how loud they are, a hundred times a second.

use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    cache::TrackFile,
    engine::Sound,
    error::{Error, Result},
};

/// How much of each song is looked at, in seconds.
const LOOK: f64 = 30.0;
/// How long one step of a sketch is, in seconds.
const STEP: f64 = 0.01;
/// The beat is looked for in this much, next to where the songs meet: people do not play like clocks.
const NEAR: f64 = 16.0;
/// Periods a beat may have: 200 to 60 a minute.
const PERIODS: (f64, f64) = (0.3, 1.0);
/// A song may be played this much faster or slower for its beat to meet the other's.
const STRETCH: f64 = 0.03;
/// How far the beat must stand out from all other sound.
const SURE: f64 = 2.6;
/// The beats that both are heard for, and how long that may be at the least.
const BEATS: f64 = 8.0;
const LEAST: f64 = 3.0;
/// The beats that the first one leaves in when the next has another tempo and only its first beat can meet.
const HAND_OVER: f64 = 2.0;
/// How long both are heard when there is no beat to go by.
const PLAIN: f64 = 3.0;
/// Below this part of its usual loudness a song counts as over, or as not begun.
const OVER: f32 = 0.2;
const BEGUN: f32 = 0.01;
/// No more than this is left out of an end that fades.
const FADES: f64 = 8.0;

/// How a piece of a song sounds, step by step.
struct Sketch {
    /// Samples in a step.
    size: f64,
    due: f64,
    count: f64,
    low: f32,
    mid: f32,
    smooth: (f32, f32),
    sums: [f32; 3],
    last: [f32; 3],
    level: Vec<f32>,
    /// How suddenly it becomes louder.
    hits: Vec<f32>,
}

impl Sketch {
    fn new(rate: u32) -> Sketch {
        let pole = |hz: f64| (1.0 - (-std::f64::consts::TAU * hz / rate as f64).exp()) as f32;
        let size = rate as f64 * STEP;
        Sketch {
            size,
            due: size,
            count: 0.0,
            low: 0.0,
            mid: 0.0,
            smooth: (pole(150.0), pole(2500.0)),
            sums: [0.0; 3],
            last: [f32::MAX; 3],
            level: vec![],
            hits: vec![],
        }
    }

    /// Goes on with more stereo sound.
    fn add(&mut self, sound: &[f32]) {
        for f in sound.as_chunks::<2>().0 {
            let x = (f[0] + f[1]) * 0.5;
            self.low += (x - self.low) * self.smooth.0;
            self.mid += (x - self.mid) * self.smooth.1;
            for (sum, part) in self.sums.iter_mut().zip([self.low, self.mid - self.low, x - self.mid]) {
                *sum += part * part;
            }
            self.count += 1.0;
            if self.count >= self.due {
                self.due += self.size;
                let n = self.size as f32;
                self.level.push((self.sums.iter().sum::<f32>() / n).sqrt());
                let mut hit = 0.0;
                for (sum, last) in self.sums.iter_mut().zip(&mut self.last) {
                    let now = (*sum / n + 1e-7).ln();
                    hit += (now - *last).max(0.0);
                    (*sum, *last) = (0.0, now);
                }
                self.hits.push(hit);
            }
        }
    }

    /// The loudness that a tenth of it is above.
    fn usual(&self) -> f32 {
        let mut l = self.level.clone();
        l.sort_by(f32::total_cmp);
        l.get(l.len() * 9 / 10).copied().unwrap_or(0.0)
    }

    /// When it is last louder than so much of the usual, in seconds from its start.
    fn last_above(&self, part: f32) -> f64 {
        let least = self.usual() * part;
        self.level.iter().rposition(|l| *l > least).map_or(0.0, |i| (i + 1) as f64 * STEP)
    }

    fn first_above(&self, part: f32) -> f64 {
        let least = self.usual() * part;
        self.level.iter().position(|l| *l > least).map_or(0.0, |i| i as f64 * STEP)
    }

    /// The beat between two times.
    fn beat(&self, from: f64, to: f64) -> Option<Beat> {
        let at = |s: f64| ((s / STEP) as usize).min(self.hits.len());
        let hits = &self.hits[at(from)..at(to)];
        if (hits.len() as f64) < 6.0 / STEP {
            return None;
        }
        let mean = hits.iter().sum::<f32>() / hits.len() as f32;
        if mean <= 0.0 {
            return None;
        }
        // Spread a little: a beat rarely lasts a whole number of steps.
        let soft: Vec<f32> =
            hits.windows(5).map(|w| (w[0] + 2.0 * w[1] + 3.0 * w[2] + 2.0 * w[3] + w[4]) / 9.0 - mean).collect();
        let alike = |lag: usize| -> f64 {
            let pairs = soft.iter().zip(&soft[lag.min(soft.len())..]);
            pairs.map(|(a, b)| (a * b) as f64).sum::<f64>() / (soft.len() - lag) as f64
        };
        // Most music has around 120 beats a minute, so of a beat and its half or double the usual one is taken.
        let fits = |lag: usize| {
            let far = (lag as f64 * STEP / 0.5).log2();
            (alike(lag) + alike(lag * 2) + 0.5 * alike(lag * 3) + 0.5 * alike(lag * 4))
                * (-0.5 * (far / 0.9).powi(2)).exp()
        };
        let lags = (PERIODS.0 / STEP) as usize..=(PERIODS.1 / STEP) as usize;
        let rough = lags.max_by(|a, b| fits(*a).total_cmp(&fits(*b)))? as f64;
        // Every beat of a comb laid over it has to meet a hit, which tells the period far better than one step.
        let mut best = (0.0, rough, 0.0);
        for i in -40..=40 {
            let period = rough + i as f64 * 0.025;
            for phase in 0..period as usize * 2 {
                let phase = phase as f64 / 2.0;
                let beats = ((hits.len() as f64 - 2.0 - phase) / period) as usize + 1;
                let sum: f64 = (0..beats)
                    .map(|b| {
                        let x = phase + b as f64 * period;
                        let (i, part) = (x as usize, x.fract() as f32);
                        (hits[i] * (1.0 - part) + hits[i + 1] * part) as f64
                    })
                    .sum();
                if sum / beats as f64 > best.0 {
                    best = (sum / beats as f64, period, phase);
                }
            }
        }
        let sure = best.0 / mean as f64;
        // A hit is counted at the end of the step it is heard in.
        Some(Beat { period: best.1 * STEP, first: at(from) as f64 * STEP + best.2 * STEP, sure })
    }
}

#[derive(Clone, Copy, Debug)]
struct Beat {
    period: f64,
    first: f64,
    sure: f64,
}

impl Beat {
    fn before(&self, t: f64) -> f64 {
        self.first + ((t - self.first) / self.period).floor() * self.period
    }

    fn after(&self, t: f64) -> f64 {
        self.first + ((t - self.first) / self.period).ceil() * self.period
    }
}

/// How one song goes over into the next, in seconds.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
pub struct Blend {
    /// Where in the first the next one comes in.
    pub out: f64,
    /// Where in the next one it begins.
    pub into: f64,
    /// For how long both are heard.
    pub long: f64,
    /// How fast the next one goes until then; 1 is its own speed.
    pub speed: f64,
}

/// Songs shorter than this are left as they are, in seconds.
const SHORT: u64 = 60;

/// How `a` goes over into `b`. It waits for both to be there, and reads half a minute of each.
pub fn between(a: &Arc<TrackFile>, b: &Arc<TrackFile>, cancel: &Arc<AtomicBool>) -> Result<Option<Blend>> {
    if a.duration_ms().min(b.duration_ms()) < SHORT * 1000 {
        return Ok(None);
    }
    let look = |f: &Arc<TrackFile>, from: f64| -> Result<(Sketch, f64)> {
        let mut d = Sound::File(f.clone()).open(cancel)?;
        let at = if from > 0.0 { d.seek(Duration::from_secs_f64(from))?.as_secs_f64() } else { 0.0 };
        let (mut s, mut buf) = (Sketch::new(d.rate()), vec![]);
        while (s.level.len() as f64) < LOOK * 1.2 / STEP && d.next(&mut buf)? {
            s.add(&buf);
        }
        f.failure().map_or(Ok((s, at)), |why| Err(Error::Refused(why)))
    };
    // The next song's start is there first, and tells soonest that it cannot be had.
    let (start, _) = look(b, 0.0)?;
    let (end, at) = look(a, a.duration_ms() as f64 / 1e3 - LOOK)?;
    Ok(Some(blend(&end, at, &start)).filter(|b| b.long > 0.0))
}

/// `end` begins `at` seconds into the first song and goes to its end; `start` is the beginning of the next.
fn blend(end: &Sketch, at: f64, start: &Sketch) -> Blend {
    let over = end.last_above(OVER).max(end.last_above(BEGUN) - FADES);
    let into = start.first_above(BEGUN);
    let plain = Blend { out: (at + over - PLAIN).max(at), into, long: PLAIN.min(over), speed: 1.0 };
    let sure = |b: &Beat| b.sure >= SURE;
    let (Some(a), Some(b)) =
        (end.beat((over - NEAR).max(0.0), over).filter(sure), start.beat(into, into + NEAR).filter(sure))
    else {
        return plain;
    };
    // Every second beat of a fast song meets every beat of a slow one.
    let speeds = [1.0, 2.0, 0.5].map(|n| b.period * n / a.period);
    let same = speeds.into_iter().find(|s| (s - 1.0).abs() <= STRETCH);
    let speed = same.unwrap_or(1.0);
    let beats = match same {
        None => HAND_OVER,
        Some(_) if a.period * BEATS >= LEAST => BEATS,
        Some(_) => BEATS * 2.0,
    };
    let long = beats * a.period;
    // What the next one has before its first beat comes before the beat of the first.
    let out = a.before(over - long) - (b.after(into) - into) / speed;
    if out < 0.0 {
        return plain;
    }
    Blend { out: at + out, into, long, speed }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48000;

    /// A drum every `period` seconds from `first` on, over a quiet chord, with silence around it.
    fn drums(period: f64, first: f64, from: f64, to: f64, long: f64) -> Sketch {
        let mut s = Sketch::new(RATE);
        let mut noise = 1u32;
        let sound: Vec<f32> = (0..(long * RATE as f64) as usize)
            .flat_map(|i| {
                let t = i as f64 / RATE as f64;
                noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                let x = if (from..to).contains(&t) {
                    let since = (t - first).rem_euclid(period);
                    let chord = (t * 220.0 * std::f64::consts::TAU).sin() * 0.05;
                    chord + (-since * 30.0).exp() * 0.5 * (noise as f64 / u32::MAX as f64 - 0.5)
                } else {
                    0.0
                };
                [x as f32; 2]
            })
            .collect();
        s.add(&sound);
        s
    }

    /// How far a time is from the nearest beat.
    fn off(t: f64, period: f64, first: f64) -> f64 {
        let r = (t - first).rem_euclid(period);
        r.min(period - r)
    }

    #[test]
    fn the_beats_of_both_meet() {
        // 120 a minute, over at 27 s of the 30; the next has 122, after 1.2 s of silence.
        let (a, b) = (60.0 / 120.0, 60.0 / 122.0);
        let end = drums(a, 0.13, 0.0, 27.0, 30.0);
        let start = drums(b, 1.5, 1.2, 30.0, 30.0);
        let m = blend(&end, 170.0, &start);
        assert!((m.into - 1.2).abs() < 0.02, "{m:?}");
        assert!((m.long - 8.0 * a).abs() < 0.01, "{m:?}");
        assert!((m.speed - b / a).abs() < 0.002, "{m:?}");
        assert!(m.out + m.long <= 197.05 && m.out + m.long > 196.0, "{m:?}");
        // The next one's beats, as they come out, on those of the first: at the start and at the end.
        for n in [0.0, 8.0] {
            let heard = m.out - 170.0 + (1.5 + n * b - m.into) / m.speed;
            assert!(off(heard, a, 0.13) < 0.012, "beat {n} is off by {} s: {m:?}", off(heard, a, 0.13));
        }
    }

    #[test]
    fn half_as_many_beats_meet_too() {
        let m = blend(&drums(0.35, 0.1, 0.0, 30.0, 30.0), 100.0, &drums(0.70, 0.3, 0.0, 30.0, 30.0));
        assert!((m.speed - 1.0).abs() < 0.003, "{m:?}");
        assert!(m.long >= LEAST, "{m:?}");
    }

    #[test]
    fn with_another_tempo_the_first_beat_falls_on_a_beat() {
        let m = blend(&drums(0.5, 0.1, 0.0, 30.0, 30.0), 100.0, &drums(0.62, 0.3, 0.0, 30.0, 30.0));
        assert_eq!(m.speed, 1.0);
        assert!(m.long < 1.5, "{m:?}");
        assert!(off(m.out - 100.0 + 0.3 - m.into, 0.5, 0.1) < 0.012, "{m:?}");
        assert!(m.out + m.long > 129.0, "{m:?}");
    }

    #[test]
    fn without_a_beat_it_is_a_plain_fade() {
        // A chord alone.
        let m = blend(&drums(100.0, -9.0, 0.0, 30.0, 30.0), 100.0, &drums(0.5, 0.3, 0.0, 30.0, 30.0));
        assert_eq!((m.speed, m.long), (1.0, PLAIN));
        assert!((m.out + m.long - 130.0).abs() < 0.05, "{m:?}");
    }

    #[test]
    fn silence_and_very_little_do_no_harm() {
        let nothing = Sketch::new(RATE);
        let m = blend(&nothing, 5.0, &nothing);
        assert!(m.out >= 5.0 && m.long == 0.0 && m.speed == 1.0, "{m:?}");
        let quiet = drums(0.5, 0.0, 9.0, 9.0, 2.0);
        assert!(blend(&quiet, 5.0, &quiet).out >= 5.0);
    }
}
