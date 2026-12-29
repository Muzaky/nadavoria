//! Signing in on Google's own page, in a window of its own (`browser`). The cookies come back through a
//! pipe, and what the browser stored is deleted.

use std::{
    io::{Read, Write},
    path::Path,
};

use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

use crate::{
    account::{can_sign, parse_cookies},
    browser,
    catalog::MUSIC,
    error::{Error, Result},
    net::usable_proxy,
    store::{Paths, Settings, read_json},
};

/// Google's sign-in for YouTube, which goes on to YouTube Music.
const START: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F";
pub(crate) const FOLDER: &str = "sign-in";

/// Opens the window and waits for it. The cookies of the account, or `Cancelled` when the user closed it.
pub fn ask(data: &Path) -> Result<String> {
    let shut = || Error::Refused("The sign-in window did not open. You can still sign in with a cookie.".into());
    let mut child = browser::child("--sign-in")?;
    // It closes itself once this end is gone.
    let _leash = child.stdin.take();
    let mut cookies = String::new();
    child.stdout.take().ok_or_else(shut)?.read_to_string(&mut cookies)?;
    let ended = child.wait()?;
    browser::forget(&data.join(FOLDER));
    if !ended.success() {
        return Err(shut());
    }
    if cookies.is_empty() { Err(Error::Cancelled) } else { Ok(cookies) }
}

/// Whether the page that is open is YouTube Music itself, which ends the way through the sign-in.
fn arrived(url: &str) -> bool {
    url.strip_prefix(MUSIC).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The other process: shows the page, writes the cookies to the pipe, and ends.
pub fn window() -> windows::core::Result<()> {
    let paths = Paths::from_env();
    let folder = paths.data.join(FOLDER);
    browser::forget(&folder);
    let settings: Settings = read_json(&paths.settings());
    browser::sign_in(START, &folder, usable_proxy(&settings.proxy).0, |page, window| {
        if !arrived(&browser::address(Some(page))) {
            return Ok(());
        }
        browser::cookies(page, MUSIC, move |all| {
            let line = all.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; ");
            if can_sign(&parse_cookies(&line)) {
                let _ = std::io::stdout().write_all(line.as_bytes());
                let _ = unsafe { DestroyWindow(window) };
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_youtube_music_itself_gives_cookies() {
        for (url, yes) in [
            ("https://music.youtube.com", true),
            ("https://music.youtube.com/?cbrd=1", true),
            ("https://music.youtube.com.evil.test/", false),
            ("https://accounts.google.com/?continue=https://music.youtube.com/", false),
            ("http://music.youtube.com/", false),
            ("", false),
        ] {
            assert_eq!(arrived(url), yes, "{url}");
        }
    }
}
