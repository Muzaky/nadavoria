//! What only the system can do: keep a secret, sign in on a site's own page, open something.

/// Whose sign-in.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Site {
    YouTube,
    Spotify,
}

/// What a phone's notification and lock screen show.
pub struct Playing<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub playing: bool,
    pub buffering: bool,
    pub live: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
}

pub mod heard;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
mod android;
#[cfg(not(windows))]
pub use self::android::*;
