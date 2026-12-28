//! What the system tells from outside the window: buttons and the network. It may come while there is no
//! player yet, or no longer one.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::player::Player;

/// Never panics: this is called from Java's side of the border.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

static PLAYER: Mutex<Weak<Player>> = Mutex::new(Weak::new());
/// Online and metered, as told last.
static NETWORK: Mutex<Option<(bool, bool)>> = Mutex::new(None);
type Hook = Box<dyn Fn() + Send>;
static CHANGED: Mutex<Option<Hook>> = Mutex::new(None);

/// Buttons go to this player from now on.
pub fn listen(player: &Arc<Player>) {
    *lock(&PLAYER) = Arc::downgrade(player);
}

/// The player is going away.
pub fn deafen() {
    *lock(&PLAYER) = Weak::new();
    *lock(&CHANGED) = None;
}

/// What a button, a headset or the system asks for, in the numbers of `Bridge.action`.
pub fn action(what: i32, ms: i64) {
    let player = lock(&PLAYER).upgrade();
    let Some(p) = player else { return };
    match what {
        0 => p.play(),
        1 => p.pause(),
        2 => p.toggle(),
        3 => p.next(),
        4 => p.previous(),
        5 => p.seek(ms.max(0) as f64 / 1000.0),
        6 => p.duck(true),
        7 => p.duck(false),
        _ => {}
    }
}

pub fn set_network(online: bool, metered: bool) {
    *lock(&NETWORK) = Some((online, metered));
    if let Some(tell) = &*lock(&CHANGED) {
        tell();
    }
}

/// Online and metered; `None` while nobody has told.
pub fn network() -> Option<(bool, bool)> {
    *lock(&NETWORK)
}

/// `changed` is called after each new word about the network.
pub fn on_network(changed: impl Fn() + Send + 'static) {
    *lock(&CHANGED) = Some(Box::new(changed));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;

    #[test]
    fn what_came_before_anybody_listened_is_kept() {
        static TOLD: AtomicUsize = AtomicUsize::new(0);
        // Without a player a button does nothing.
        (0..9).for_each(|what| action(what, -1));
        assert_eq!(network(), None);
        set_network(true, true);
        assert_eq!(network(), Some((true, true)));
        on_network(|| _ = TOLD.fetch_add(1, Relaxed));
        set_network(false, false);
        assert_eq!((network(), TOLD.load(Relaxed)), (Some((false, false)), 1));
        deafen();
        set_network(true, false);
        assert_eq!((network(), TOLD.load(Relaxed)), (Some((true, false)), 1));
    }
}
