//! The sleep timer as the window shows it: what the player says goes to `Sleep`, and what is chosen there comes back.
use std::{sync::Arc, time::Duration};

use slint::Global;

use crate::{
    AppWindow, Sleep as Shown,
    player::{Player, Sleep},
};

pub fn connect(window: &AppWindow, player: Arc<Player>) {
    Shown::get(window).on_set(move |minutes| player.set_sleep(chosen(minutes)));
}

pub fn show(window: &AppWindow, sleep: Sleep) {
    let (kind, left) = words(sleep);
    let to = Shown::get(window);
    to.set_kind(kind);
    to.set_left(left.into());
}

/// `Sleep.kind` and `Sleep.left`.
fn words(sleep: Sleep) -> (i32, String) {
    match sleep {
        Sleep::Off => (0, String::new()),
        // As the player tells of it: at each new minute, rounded up.
        Sleep::In(left) => (1, format!("{} min", left.as_millis().div_ceil(60_000).max(1))),
        Sleep::EndOfTrack => (2, String::new()),
    }
}

/// What `Sleep.set` asks for.
fn chosen(minutes: i32) -> Sleep {
    match minutes {
        ..0 => Sleep::EndOfTrack,
        0 => Sleep::Off,
        _ => Sleep::In(Duration::from_secs(minutes as u64 * 60)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_is_rounded_up_and_never_nothing() {
        let left = |ms| words(Sleep::In(Duration::from_millis(ms)));
        assert_eq!(left(0), (1, "1 min".into()));
        assert_eq!(left(1), (1, "1 min".into()));
        assert_eq!(left(60_000), (1, "1 min".into()));
        assert_eq!(left(60_001), (1, "2 min".into()));
        assert_eq!(left(13 * 60_000 + 500), (1, "14 min".into()));
        assert_eq!(left(3_600_000), (1, "60 min".into()));
        assert_eq!(words(Sleep::Off), (0, String::new()));
        assert_eq!(words(Sleep::EndOfTrack), (2, String::new()));
    }

    #[test]
    fn a_choice_is_minutes_off_or_the_end_of_the_song() {
        assert_eq!(chosen(15), Sleep::In(Duration::from_secs(900)));
        assert_eq!(chosen(0), Sleep::Off);
        assert_eq!(chosen(-1), Sleep::EndOfTrack);
    }
}
