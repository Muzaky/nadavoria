//! "Listen with friends": where a room is, on whose clock, and what to do about being off. No sound and no
//! network here: `link` is the connection, `say` what goes over it, `live` the room that is open.

pub mod link;
pub mod live;
pub mod say;

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// A time on a device's own clock, in microseconds. Two devices' clocks have nothing in common.
pub type Micros = i64;

/// Answers kept to learn the host's clock from.
const ANSWERS: usize = 10;
/// How far two clocks may drift apart: 1 in this many.
const DRIFT: Micros = 20_000;

const FINE: f64 = 0.030;
const CLOSE: f64 = 0.015;
const FAR: f64 = 0.100;
/// So many jumps in a row may miss; on a player that starts now sooner, now later, `ROUGH` is far after that.
const TRIES: u32 = 3;
const ROUGH: f64 = 0.200;
/// Half a percent, which shifts the pitch by under a tenth of a semitone.
const BEND_PPM: i32 = 2500;
/// After a jump the sound needs a moment to be steady.
const QUIET: Micros = 1_000_000;
/// How long the sound takes to start after a jump, until one was seen; measured on Windows.
const LEAD: f64 = 0.25;
/// How long a player may be a song before or after the room.
const SEAM: Micros = 2_000_000;
/// Being later than this after a jump is a slow network, not a slow start.
const SLOW: f64 = 1.5;

/// How far the host's clock is ahead of this one.
#[derive(Default)]
pub struct Clock {
    /// When it came, its round trip, and what it says.
    answers: VecDeque<(Micros, Micros, Micros)>,
}

/// How long to wait after so many questions: close together to begin with, then apart, since on a slow way
/// those queue behind each other, then only against drift.
pub fn ask_again(asked: u32) -> Micros {
    match asked {
        0..5 => 1_000_000 / 16,
        5..15 => 1_000_000,
        _ => 60_000_000,
    }
}

impl Clock {
    /// A question sent at `asked` and answered at `back`, which the host got and answered at `there`.
    pub fn answer(&mut self, asked: Micros, there: (Micros, Micros), back: Micros) {
        let round = (back - asked) - (there.1 - there.0);
        if round < 0 {
            return;
        }
        if self.answers.len() == ANSWERS {
            self.answers.pop_front();
        }
        self.answers.push_back((back, round, ((there.0 - asked) + (there.1 - back)) / 2));
    }

    /// The best answer is the one with the shortest way; an old one may have drifted.
    pub fn ahead(&self, now: Micros) -> Option<Micros> {
        self.answers.iter().min_by_key(|a| a.1 / 2 + (now - a.0) / DRIFT).map(|a| a.2)
    }
}

/// Where the room is: `at` seconds into the song at `time` on the host's clock.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Place {
    pub at: f64,
    pub time: Micros,
    pub playing: bool,
}

impl Place {
    pub fn at(&self, host_now: Micros) -> f64 {
        if self.playing { self.at + (host_now - self.time) as f64 / 1e6 } else { self.at }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Do {
    Nothing,
    /// Play this much faster, in millionths.
    Bend(i32),
    /// Go to where the room is, and this many seconds further.
    Jump(f64),
}

/// Keeps this player with the room.
pub struct Follow {
    bend: i32,
    quiet_until: Micros,
    jumped: bool,
    /// Jumps since it was last near.
    tries: u32,
    /// Since when another song plays here than in the room.
    apart: Option<Micros>,
    /// How long the sound takes to start after a jump.
    lead: f64,
}

impl Default for Follow {
    fn default() -> Follow {
        Follow { bend: 0, quiet_until: 0, jumped: false, tries: 0, apart: None, lead: LEAD }
    }
}

impl Follow {
    /// `off` is how many seconds this player is ahead of the room.
    pub fn look(&mut self, off: f64, now: Micros) -> Do {
        if now < self.quiet_until {
            return Do::Nothing;
        }
        if std::mem::take(&mut self.jumped) && off.abs() < SLOW {
            self.lead = (self.lead - off).clamp(0.0, SLOW);
        }
        if off.abs() > if self.tries < TRIES { FAR } else { ROUGH } {
            return Do::Jump(self.jump(now));
        }
        if off.abs() <= FAR {
            self.tries = 0;
        }
        let bend = match self.bend {
            0 if off.abs() > FINE => -BEND_PPM * off.signum() as i32,
            // Close enough, or past it.
            b if b != 0 && (off.abs() < CLOSE || (off > 0.0) == (b > 0)) => 0,
            b => b,
        };
        if bend == self.bend {
            return Do::Nothing;
        }
        self.bend = bend;
        Do::Bend(bend)
    }

    /// Whether to go to the room's song. At the seam of two songs one player is there a little sooner than
    /// the other, and what the host tells takes its way, so a neighbour is waited for.
    pub fn elsewhere(&mut self, here: Option<usize>, song: usize, now: Micros) -> bool {
        match here {
            Some(h) if h == song => {
                self.apart = None;
                false
            }
            Some(h) if h.abs_diff(song) == 1 => now - *self.apart.get_or_insert(now) > SEAM,
            _ => true,
        }
    }

    /// The player goes to the room's place, for whatever reason. Says how much further to aim.
    pub fn jump(&mut self, now: Micros) -> f64 {
        (self.bend, self.jumped, self.apart, self.quiet_until) = (0, true, None, now + QUIET);
        self.tries += 1;
        self.lead
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: Micros = 1_000_000;

    /// A question to a host whose clock is `ahead`, with these ways there and back.
    fn ask(c: &mut Clock, at: Micros, ahead: Micros, there: Micros, back: Micros) {
        let got = at + there + ahead;
        c.answer(at, (got, got + 500), at + there + 500 + back);
    }

    #[test]
    fn the_clock_is_learned_from_the_shortest_way() {
        let mut c = Clock::default();
        assert_eq!(c.ahead(0), None);
        ask(&mut c, 0, 7 * S, 400_000, 140_000);
        ask(&mut c, S, 7 * S, 141_000, 140_000);
        ask(&mut c, 2 * S, 7 * S, 140_000, 900_000);
        let off = c.ahead(3 * S).unwrap() - 7 * S;
        assert!(off.abs() <= 500, "{off}");
    }

    #[test]
    fn a_clock_behind_works_too() {
        let mut c = Clock::default();
        ask(&mut c, 50 * S, -40 * S, 20_000, 20_000);
        assert_eq!(c.ahead(51 * S), Some(-40 * S));
    }

    #[test]
    fn an_old_answer_gives_way_when_clocks_drift() {
        let mut c = Clock::default();
        ask(&mut c, 0, 0, 10_000, 10_000);
        // An hour later, 50 millionths apart, over a slightly slower way.
        ask(&mut c, 3600 * S, 180_000, 15_000, 15_000);
        assert_eq!(c.ahead(3601 * S), Some(180_000));
    }

    #[test]
    fn an_impossible_answer_is_left_out() {
        let mut c = Clock::default();
        c.answer(S, (0, 5 * S), 2 * S);
        assert_eq!(c.ahead(2 * S), None);
    }

    #[test]
    fn a_place_moves_only_while_playing() {
        let p = Place { at: 10.0, time: 5 * S, playing: true };
        assert_eq!(p.at(7 * S + S / 2), 12.5);
        assert_eq!(Place { playing: false, ..p }.at(90 * S), 10.0);
    }

    #[test]
    fn small_is_left_alone_and_medium_is_bent_until_close() {
        let mut f = Follow::default();
        assert_eq!(f.look(0.029, 0), Do::Nothing);
        assert_eq!(f.look(-0.029, 0), Do::Nothing);
        // Ahead: slower.
        assert_eq!(f.look(0.031, 0), Do::Bend(-BEND_PPM));
        assert_eq!(f.look(0.016, S), Do::Nothing);
        assert_eq!(f.look(0.014, 2 * S), Do::Bend(0));
        assert_eq!(f.look(0.020, 3 * S), Do::Nothing);
        // Behind: faster, and it ends when the other side is reached at once.
        assert_eq!(f.look(-0.099, 4 * S), Do::Bend(BEND_PPM));
        assert_eq!(f.look(0.025, 5 * S), Do::Bend(0));
    }

    #[test]
    fn far_off_is_one_jump_and_then_quiet() {
        let mut f = Follow::default();
        assert_eq!(f.look(-0.101, 0), Do::Jump(LEAD));
        assert_eq!(f.look(-5.0, S / 2), Do::Nothing);
        assert!(matches!(f.look(-5.0, 2 * S), Do::Jump(_)));
    }

    #[test]
    fn a_player_that_starts_unevenly_is_not_sent_about_for_ever() {
        let mut f = Follow::default();
        for i in 0..3 {
            assert!(matches!(f.look(if i % 2 == 0 { -0.15 } else { 0.15 }, i * 2 * S), Do::Jump(_)));
        }
        assert_eq!(f.look(0.15, 6 * S), Do::Bend(-BEND_PPM));
        assert!(matches!(f.look(0.3, 7 * S), Do::Jump(_)));
        // Once it was near, 0.15 s is far again.
        assert_eq!(f.look(0.01, 9 * S), Do::Nothing);
        assert!(matches!(f.look(0.15, 10 * S), Do::Jump(_)));
    }

    #[test]
    fn a_jump_learns_how_long_the_start_takes() {
        let mut f = Follow::default();
        assert_eq!(f.look(-9.0, 0), Do::Jump(LEAD));
        // It came in 0.25 s late, so the next jump aims that much further.
        assert_eq!(f.look(-0.25, 4 * S), Do::Jump(LEAD + 0.25));
        assert_eq!(f.look(0.01, 8 * S), Do::Nothing);
        assert!((f.jump(9 * S) - LEAD - 0.24).abs() < 1e-9);
    }

    #[test]
    fn a_slow_network_teaches_nothing() {
        let mut f = Follow::default();
        assert_eq!(f.look(-9.0, 0), Do::Jump(LEAD));
        assert_eq!(f.look(-6.0, 4 * S), Do::Jump(LEAD));
    }

    #[test]
    fn a_burst_that_queued_is_put_right_within_seconds() {
        // As measured through a server far away: 280 ms each way, and questions sent close together all wait on the way, the first too.
        let (mut c, mut now, mut last) = (Clock::default(), 0, 0);
        for asked in 0.. {
            if now > 5 * S {
                break;
            }
            let queue = if now - last < S / 2 { 400_000 } else { 0 };
            let there = now + 280_000 + queue + 7 * S;
            c.answer(now, (there, there), now + 560_000 + queue);
            last = now;
            now += ask_again(asked + 1);
        }
        assert!((c.ahead(now).unwrap() - 7 * S).abs() < 10_000);
    }

    #[test]
    fn at_the_seam_of_two_songs_nobody_jumps() {
        let mut f = Follow::default();
        assert!(f.elsewhere(None, 0, 0));
        assert!(!f.elsewhere(Some(0), 0, S));
        // The next song has begun here, and the room follows within the second.
        assert!(!f.elsewhere(Some(1), 0, 10 * S));
        assert!(!f.elsewhere(Some(1), 0, 11 * S));
        assert!(!f.elsewhere(Some(1), 1, 11 * S));
        // The host went on to the next song by hand: it is still another one after a while.
        assert!(!f.elsewhere(Some(1), 2, 60 * S));
        assert!(f.elsewhere(Some(1), 2, 63 * S));
        assert!(f.elsewhere(Some(1), 5, 70 * S));
    }

    #[test]
    fn a_jump_ends_a_bend() {
        let mut f = Follow::default();
        assert_eq!(f.look(-0.1, 0), Do::Bend(BEND_PPM));
        assert_eq!(f.look(-0.5, S), Do::Jump(LEAD));
        assert_eq!(f.look(0.02, 5 * S), Do::Nothing);
    }
}
