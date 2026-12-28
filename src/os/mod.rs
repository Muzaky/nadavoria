//! What only the system can do: keep a secret, sign in on a site's own page, open something.

/// Whose sign-in.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Site {
    YouTube,
    Spotify,
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
mod android;
#[cfg(not(windows))]
pub use self::android::*;
