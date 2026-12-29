//! When the system is to be told something: the notification and lock screen, their cover, and the screen
//! that stays on. Each telling costs battery, so only what changed is told.

use std::time::Instant;

use crate::player::Snapshot;

/// A position this far from where the song should be by now is a seek.
const JUMP_MS: i64 = 1500;

#[derive(Debug, PartialEq)]
pub(super) enum Say {
    Nothing,
    Show,
    Hide,
}

/// What was told last.
#[derive(Default)]
pub(super) struct Notice {
    shown: Option<(Snapshot, Instant)>,
    awake: bool,
    cover: String,
    covered: bool,
}

impl Notice {
    pub(super) fn say(&mut self, s: &Snapshot, now: Instant) -> Say {
        if s.track.is_none() {
            // Java's side forgets the cover with the rest.
            (self.cover, self.covered) = (String::new(), false);
            return if self.shown.take().is_some() { Say::Hide } else { Say::Nothing };
        }
        let due = match &self.shown {
            // What came back from the last time waits until it is played.
            None => s.playing,
            Some((was, at)) => {
                let moved = if was.playing && !was.buffering { now.duration_since(*at).as_millis() as i64 } else { 0 };
                told(was) != told(s) || (ms(s.position_s) - ms(was.position_s) - moved).abs() > JUMP_MS
            }
        };
        if !due {
            return Say::Nothing;
        }
        self.shown = Some((s.clone(), now));
        Say::Show
    }

    /// The cover of the song that was told of; none while nothing was.
    pub(super) fn thumb(&self) -> Option<String> {
        self.shown.as_ref().and_then(|(s, _)| s.track.as_ref()).map(|t| t.thumb.clone())
    }

    /// What to tell about keeping the screen on, if that changed.
    pub(super) fn awake(&mut self, lyrics: bool, playing: bool) -> Option<bool> {
        let on = lyrics && playing;
        (std::mem::replace(&mut self.awake, on) != on).then_some(on)
    }

    /// The picture to hand over for the cover at `of`, or none for "no picture"; nothing while that was done.
    pub(super) fn cover<T>(&mut self, of: &str, picture: Option<T>) -> Option<Option<T>> {
        if of == self.cover && (self.covered || picture.is_none()) {
            return None;
        }
        self.cover = of.into();
        self.covered = picture.is_some();
        Some(picture)
    }
}

pub(super) fn ms(seconds: f64) -> i64 {
    (seconds * 1000.0) as i64
}

/// All that the notification shows, but for the position.
fn told(s: &Snapshot) -> impl PartialEq + '_ {
    let t = s.track.as_ref().map(|t| (&t.video_id, &t.title, &t.artist, &t.album));
    (t, s.playing, s.buffering, s.live, ms(s.duration_s))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{model::Track, player::Sleep, queue::Repeat};

    fn at(id: &str, playing: bool, position_s: f64) -> Snapshot {
        let track = (!id.is_empty()).then(|| Track { video_id: id.into(), title: id.into(), ..Track::default() });
        Snapshot {
            track,
            index: None,
            playing,
            buffering: false,
            position_s,
            duration_s: 200.0,
            volume: 1.0,
            shuffle: false,
            repeat: Repeat::Off,
            message: String::new(),
            live: false,
            last: true,
            queue_version: 0,
            sleep: Sleep::Off,
            brief: false,
            guest: None,
        }
    }

    #[test]
    fn show_is_due_on_a_change_or_a_seek_and_not_on_a_tick() {
        use Say::*;
        let (mut n, start) = (Notice::default(), Instant::now());
        let t = |ms| start + Duration::from_millis(ms);
        assert_eq!(n.say(&at("", false, 0.0), t(0)), Nothing);
        // What came back from the last time waits until it is played: nobody is asked for notifications before.
        assert_eq!(n.say(&at("a", false, 30.0), t(0)), Nothing);
        assert_eq!(n.say(&at("a", true, 30.0), t(100)), Show);
        assert_eq!(n.say(&at("a", true, 30.5), t(600)), Nothing);
        // A report that comes late is no seek.
        assert_eq!(n.say(&at("a", true, 30.5), t(1400)), Nothing);
        assert_eq!(n.say(&at("a", true, 90.0), t(1500)), Show, "seek ahead");
        assert_eq!(n.say(&at("a", true, 2.0), t(1600)), Show, "seek back");
        assert_eq!(n.say(&Snapshot { buffering: true, ..at("a", true, 2.0) }, t(1700)), Show);
        // While it waits the song does not move on, however long that takes.
        assert_eq!(n.say(&Snapshot { buffering: true, ..at("a", true, 2.0) }, t(60_000)), Nothing);
        assert_eq!(n.say(&at("a", true, 2.0), t(60_100)), Show);
        assert_eq!(n.say(&at("a", false, 2.2), t(60_300)), Show, "pause");
        assert_eq!(n.say(&at("a", false, 2.2), t(90_000)), Nothing);
        assert_eq!(n.say(&at("b", true, 0.0), t(90_100)), Show, "another song");
        assert_eq!(n.say(&Snapshot { duration_s: 201.0, ..at("b", true, 0.1) }, t(90_200)), Show);
        assert_eq!(n.say(&at("", false, 0.0), t(90_300)), Hide);
        assert_eq!(n.say(&at("", false, 0.0), t(90_400)), Nothing);
    }

    #[test]
    fn the_screen_stays_on_only_for_lyrics_that_play_and_is_told_once() {
        let mut n = Notice::default();
        assert_eq!(n.awake(false, true), None);
        assert_eq!(n.awake(true, true), Some(true));
        assert_eq!(n.awake(true, true), None);
        assert_eq!(n.awake(true, false), Some(false));
        assert_eq!(n.awake(false, false), None);
    }

    #[test]
    fn a_cover_is_handed_over_once_and_again_after_hiding() {
        let mut n = Notice::default();
        assert_eq!(n.cover("", None::<u8>), None);
        // Not here yet: the one of the song before goes.
        assert_eq!(n.cover("x", None::<u8>), Some(None));
        assert_eq!(n.cover("x", None::<u8>), None);
        assert_eq!(n.cover("x", Some(1)), Some(Some(1)));
        assert_eq!(n.cover("x", Some(1)), None);
        assert_eq!(n.cover("y", Some(2)), Some(Some(2)));
        n.say(&at("a", true, 0.0), Instant::now());
        n.say(&at("", false, 0.0), Instant::now());
        assert_eq!(n.cover("y", Some(2)), Some(Some(2)));
    }
}
