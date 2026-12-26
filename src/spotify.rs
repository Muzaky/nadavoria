//! Spotify: signing in, and what it shows. Its own web player reads it, in a process of its own (`page`),
//! which keeps the cookies and tokens to itself. Nothing is changed there, and nothing plays from there:
//! `matching` finds the songs on YouTube Music.

use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

mod page;
pub mod parse;

pub use page::serve;
use page::{Answer, Job};

use crate::{
    browser,
    error::{Error, Result},
    log,
    model::{Card, CardKind, Page, Shelf, Track},
    net::usable_proxy,
    store::{Paths, Settings, read_json, write_json},
};

const SITE: &str = "https://open.spotify.com/";
const START: &str = "https://accounts.spotify.com/login?continue=https%3A%2F%2Fopen.spotify.com%2F";
/// Where the browser keeps the sign-in.
const FOLDER: &str = "spotify";
/// The list of liked songs.
pub const LIKED: &str = "spotify:collection:tracks";
/// Answers of a long library, 100 entries each.
const MAX_LIBRARY: usize = 10;

/// Whether an id is one of Spotify's.
pub fn is_theirs(id: &str) -> bool {
    id.starts_with("spotify:")
}

/// Who signed in, as far as this computer has to know.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Me {
    signed_in: bool,
    name: String,
}

/// The process that reads, and both ends of its pipe.
struct Reader {
    child: Child,
    ask: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Reader {
    fn start() -> Result<Reader> {
        let mut child = browser::child("--spotify")?;
        let (Some(ask), Some(answers)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(Error::Refused("Spotify's page did not open.".into()));
        };
        Ok(Reader { child, ask, answers: BufReader::new(answers) })
    }

    fn ask(&mut self, job: &Job) -> std::io::Result<Answer> {
        let line = serde_json::to_string(job)?;
        writeln!(self.ask, "{line}")?;
        let mut answer = String::new();
        self.answers.read_line(&mut answer)?;
        Ok(serde_json::from_str(&answer)?)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What somebody has in their library.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Library {
    pub playlists: Vec<Card>,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
}

pub struct Spotify {
    data: PathBuf,
    me: Mutex<Me>,
    /// Spotify ended the sign-in.
    refused: AtomicBool,
    reader: Mutex<Option<Reader>>,
}

impl Spotify {
    pub fn open(data: &Path) -> Spotify {
        let me = Mutex::new(read_json(&data.join("spotify.json")));
        Spotify { data: data.into(), me, refused: AtomicBool::new(false), reader: Mutex::default() }
    }

    pub fn signed_in(&self) -> bool {
        self.me.lock().unwrap().signed_in
    }

    pub fn name(&self) -> String {
        self.me.lock().unwrap().name.clone()
    }

    pub fn refused(&self) -> bool {
        self.refused.load(Relaxed)
    }

    fn know(&self, me: Me) -> Result<()> {
        *self.me.lock().unwrap() = me.clone();
        write_json(&self.data.join("spotify.json"), &me)
    }

    /// Opens Spotify's sign-in and waits for it; `Cancelled` when the user closed it.
    pub fn sign_in(&self) -> Result<()> {
        // It has the browser's files open, perhaps with other options.
        self.reader.lock().unwrap().take();
        let shut = || Error::Refused("Spotify's sign-in window did not open.".into());
        let mut child = browser::child("--spotify-sign-in")?;
        let _leash = child.stdin.take();
        let mut said = String::new();
        child.stdout.take().ok_or_else(shut)?.read_to_string(&mut said)?;
        if !child.wait()?.success() {
            return Err(shut());
        }
        if said.is_empty() {
            return Err(Error::Cancelled);
        }
        self.refused.store(false, Relaxed);
        self.know(Me { signed_in: true, name: String::new() })
    }

    /// Deletes all that the browser kept, the sign-in with it.
    pub fn sign_out(&self) -> Result<()> {
        // Nobody may start another one until the files are gone.
        let mut reader = self.reader.lock().unwrap();
        reader.take();
        self.refused.store(false, Relaxed);
        self.know(Me::default())?;
        if !browser::forget(&self.data.join(FOLDER)) {
            let folder = self.data.join(FOLDER);
            let why = format!("Your Spotify sign-in is still in {}. Delete that folder.", folder.display());
            return Err(Error::Refused(why));
        }
        Ok(())
    }

    fn ask(&self, job: Job) -> Result<Value> {
        if !self.signed_in() {
            return Err(Error::NoSpotify);
        }
        let a = {
            let mut reader = self.reader.lock().unwrap();
            // Signed out while this waited.
            if !self.signed_in() {
                return Err(Error::NoSpotify);
            }
            let old = reader.as_mut().and_then(|r| r.ask(&job).ok());
            match old {
                Some(a) => a,
                // It ends when it was idle for a while.
                None => {
                    let mut new = Reader::start()?;
                    let a = new.ask(&job).map_err(|e| {
                        log::line(&format!("Spotify's page ended: {e}"));
                        Error::Refused("Spotify's page did not open.".into())
                    })?;
                    *reader = Some(new);
                    a
                }
            }
        };
        if a.offline {
            return Err(Error::Net("Spotify's page did not load".into()));
        }
        self.refused.store(!a.signed_in, Relaxed);
        if !a.signed_in {
            return Err(Error::NoSpotify);
        }
        if !a.name.is_empty() && a.name != self.name() {
            self.know(Me { signed_in: true, name: a.name })?;
        }
        if a.data.is_null() {
            log::line(&format!("Spotify: no {} came", job.kind));
            return Err(Error::Refused("Spotify did not answer. Try again in a moment.".into()));
        }
        Ok(a.data)
    }

    /// The shelves of its home, as they are now.
    pub fn home(&self) -> Result<Vec<Shelf>> {
        let job = Job { url: SITE.into(), kind: "home".into(), fresh: true, ..Job::default() };
        Ok(parse::home(&self.ask(job)?))
    }

    /// The first playlists somebody has, for home: its page asks for them, too.
    pub fn first_playlists(&self) -> Result<Vec<Card>> {
        let mut some = Library::default();
        let job = Job { url: SITE.into(), kind: "library".into(), brief: true, ..Job::default() };
        parse::library(&self.ask(job)?, &mut some);
        Ok(some.playlists)
    }

    pub fn library(&self) -> Result<Library> {
        let mut all = Library::default();
        let mut offset = 0;
        for _ in 0..MAX_LIBRARY {
            let job = Job { url: SITE.into(), kind: "library".into(), offset, ..Job::default() };
            let data = self.ask(job)?;
            let (read, total) = parse::library(&data, &mut all);
            offset += read;
            if read == 0 || offset >= total {
                break;
            }
        }
        Ok(all)
    }

    pub fn page(&self, kind: CardKind, id: &str) -> Result<Page> {
        let job = job(kind, id).ok_or(Error::Refused("Spotify does not have this page.".into()))?;
        parse::page(kind, id, 0, &self.ask(job)?)
    }

    /// The songs after those that `page` or this gave, and what asks for the ones after them.
    pub fn more(&self, token: &str) -> Result<(Vec<Track>, Option<String>)> {
        let next = token.split_once('#').and_then(|(id, at)| Some((id, at.parse().ok()?)));
        let (id, offset) = next.ok_or(Error::Parse("a list's token"))?;
        let kind = if id.starts_with("spotify:album:") { CardKind::Album } else { CardKind::Playlist };
        let job = Job { offset, ..job(kind, id).ok_or(Error::Parse("a list's token"))? };
        let page = parse::page(kind, id, offset, &self.ask(job)?)?;
        Ok((page.tracks, page.more))
    }
}

/// How to ask for a page. Only for ids that are what they should be, as they go into an address.
fn job(kind: CardKind, id: &str) -> Option<Job> {
    if id == LIKED {
        return Some(Job { url: format!("{SITE}collection/tracks"), kind: "liked".into(), ..Job::default() });
    }
    let kind = match kind {
        CardKind::Album => "album",
        CardKind::Artist => "artist",
        CardKind::Playlist => "playlist",
        CardKind::Podcast => return None,
    };
    let bare = id.strip_prefix("spotify:")?.strip_prefix(kind)?.strip_prefix(':')?;
    let good = !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_alphanumeric());
    good.then(|| Job { url: format!("{SITE}{kind}/{bare}"), kind: kind.into(), uri: id.into(), ..Job::default() })
}

/// The other process that signs in: says so to the pipe, and ends.
pub fn window() -> windows::core::Result<()> {
    let paths = Paths::from_env();
    let settings: Settings = read_json(&paths.settings());
    browser::sign_in(START, &paths.data.join(FOLDER), usable_proxy(&settings.proxy).0, |page, window| {
        if !browser::address(Some(page)).starts_with(SITE) {
            return Ok(());
        }
        browser::cookies(page, SITE, move |all| {
            if page::signed_in(&all) {
                let _ = std::io::stdout().write_all(b"yes");
                let _ = unsafe { DestroyWindow(window) };
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_ids_become_addresses() {
        let j = job(CardKind::Playlist, "spotify:playlist:37i9dQZF1DX4o1oenSJRJd").unwrap();
        assert_eq!(j.url, "https://open.spotify.com/playlist/37i9dQZF1DX4o1oenSJRJd");
        assert_eq!((&*j.kind, &*j.uri), ("playlist", "spotify:playlist:37i9dQZF1DX4o1oenSJRJd"));
        assert_eq!(job(CardKind::Playlist, LIKED).unwrap().url, "https://open.spotify.com/collection/tracks");
        for bad in
            ["spotify:playlist:../../logout", "spotify:album:a", "spotify:playlist:", "PL123", "spotify:playlist:a?b=c"]
        {
            assert!(job(CardKind::Playlist, bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn nothing_is_asked_until_somebody_signs_in() {
        let d = tempfile::tempdir().unwrap();
        let s = Spotify::open(d.path());
        assert!(!s.signed_in());
        assert!(matches!(s.home(), Err(Error::NoSpotify)));
        assert!(s.reader.lock().unwrap().is_none() && !d.path().join(FOLDER).exists());
    }

    #[test]
    fn signing_out_leaves_nothing_behind() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(FOLDER)).unwrap();
        std::fs::write(d.path().join(FOLDER).join("Cookies"), "x").unwrap();
        let s = Spotify::open(d.path());
        s.know(Me { signed_in: true, name: "Ann".into() }).unwrap();
        let again = Spotify::open(d.path());
        assert_eq!((again.signed_in(), &*again.name()), (true, "Ann"));
        again.sign_out().unwrap();
        assert!(!d.path().join(FOLDER).exists() && !Spotify::open(d.path()).signed_in());
        assert!(!std::fs::read_to_string(d.path().join("spotify.json")).unwrap().contains("Ann"));
    }
}
