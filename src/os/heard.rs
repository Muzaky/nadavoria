//! What the system tells from outside the window: buttons and the network. It may come while there is no
//! player yet, or no longer one.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use crate::{player::Player, room::say};

/// Never panics: this is called from Java's side of the border.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

static PLAYER: Mutex<Weak<Player>> = Mutex::new(Weak::new());
/// Online and metered, as told last.
static NETWORK: Mutex<Option<(bool, bool)>> = Mutex::new(None);
type Hook = Box<dyn Fn() + Send>;
static CHANGED: Mutex<Option<Hook>> = Mutex::new(None);
/// Where another start of the app leaves an invite, as this one runs already.
static INVITES: Mutex<Option<PathBuf>> = Mutex::new(None);
/// One that the system told of.
static INVITE: Mutex<Option<String>> = Mutex::new(None);
static INVITED: Mutex<Option<Hook>> = Mutex::new(None);
static FRONT: Mutex<Option<Hook>> = Mutex::new(None);

/// Buttons go to this player from now on.
pub fn listen(player: &Arc<Player>) {
    *lock(&PLAYER) = Arc::downgrade(player);
}

/// The player is going away.
pub fn deafen() {
    *lock(&PLAYER) = Weak::new();
    *lock(&CHANGED) = None;
    *lock(&INVITED) = None;
    *lock(&FRONT) = None;
}

/// Other starts of the app leave invites in the folder `data`.
pub fn keep_invites(data: &Path) {
    *lock(&INVITES) = Some(invites(data));
}

fn invites(data: &Path) -> PathBuf {
    data.join("invite")
}

/// Leaves an invite's code for the app that uses the folder `data`. Anybody may have written the link: only a code
/// comes out of it, and that asks before it does something.
pub fn leave_invite(data: &Path, link: &str) {
    let code = say::code(link);
    if code.len() == say::CODE {
        let _ = std::fs::create_dir_all(data);
        let _ = std::fs::write(invites(data), code);
    }
}

/// The system was asked to open this link.
pub fn set_invite(link: &str) {
    *lock(&INVITE) = Some(link.into());
    look_for_invite();
}

/// There may be an invite now.
pub fn look_for_invite() {
    if let Some(tell) = &*lock(&INVITED) {
        tell();
    }
}

/// The code of an invite, once.
pub fn invite() -> Option<String> {
    let left = lock(&INVITES).clone().and_then(|file| {
        let link = std::fs::read_to_string(&file).ok()?;
        let _ = std::fs::remove_file(&file);
        Some(link)
    });
    lock(&INVITE).take().or(left).map(|link| say::code(&link)).filter(|c| c.len() == say::CODE)
}

/// `came` is called whenever there may be an invite.
pub fn on_invite(came: impl Fn() + Send + 'static) {
    *lock(&INVITED) = Some(Box::new(came));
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

/// The app is in sight again.
pub fn came_to_front() {
    if let Some(tell) = &*lock(&FRONT) {
        tell();
    }
}

/// `came` is called whenever the app comes to the front.
pub fn on_front(came: impl Fn() + Send + 'static) {
    *lock(&FRONT) = Some(Box::new(came));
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
        assert_eq!(invite(), None);
        let d = tempfile::tempdir().unwrap();
        keep_invites(d.path());
        set_invite("nadavoria://join/K7P");
        assert_eq!(invite(), None, "half a code");
        leave_invite(d.path(), "nadavoria://join/k7p2mx/");
        on_invite(|| _ = TOLD.fetch_add(1, Relaxed));
        assert_eq!((invite(), invite()), (Some("K7P2MX".into()), None), "once");
        set_invite("nadavoria://join/K7P-2MX");
        assert_eq!((invite(), TOLD.load(Relaxed)), (Some("K7P2MX".into()), 2));
        came_to_front();
        on_front(|| _ = TOLD.fetch_add(1, Relaxed));
        came_to_front();
        assert_eq!(TOLD.load(Relaxed), 3);
        deafen();
        came_to_front();
        look_for_invite();
        set_network(true, false);
        assert_eq!((network(), TOLD.load(Relaxed)), (Some((true, false)), 3));
    }
}
