//! Spotify: signing in, and what it shows. Its own web player is asked directly (`api`), with the
//! cookie sealed for this Windows user; the tokens and the requests are made here. Nothing is
//! changed there, and nothing plays from Spotify: `matching` finds the songs on YouTube Music.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

pub mod api;
pub mod parse;

use api::Api;
use crate::{
    browser,
    error::{Error, Result},
    model::{Card, CardKind, Page, Shelf, Track},
    net::{Http, usable_proxy},
    store::{self, Paths, Settings, read_json, write_json},
};

const SITE: &str = "https://open.spotify.com/";
const START: &str = "https://accounts.spotify.com/login?continue=https%3A%2F%2Fopen.spotify.com%2F";
/// Where the browser keeps the sign-in; the sealed session cookie is kept there too.
const FOLDER: &str = "spotify";
/// The cookie that says somebody is signed in.
const SESSION: &str = "sp_dc";
/// The sealed cookie, inside the browser's folder so that signing out deletes it with the rest.
const SEALED: &str = "session.dpapi";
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
    api: Arc<Api>,
    /// One sign-in window at a time.
    signing: Mutex<()>,
}

impl Spotify {
    pub fn open(data: &Path) -> Spotify {
        let me = Mutex::new(read_json(&data.join("spotify.json")));
        Spotify {
            data: data.into(),
            me,
            refused: AtomicBool::new(false),
            api: Arc::new(open_api(data)),
            signing: Mutex::new(()),
        }
    }

    pub fn signed_in(&self) -> bool {
        self.api.has_cookie()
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
}

/// The client the app asks with: the cookie unsealed when one was kept, and the proxy from Settings.
fn open_api(data: &Path) -> Api {
    let settings: Settings = read_json(&data.join("settings.json"));
    let http = Http::new(usable_proxy(&settings.proxy).0).unwrap_or_else(|_| Http::new(None).expect("a client"));
    let cookie = std::fs::read(session_file(data))
        .ok()
        .and_then(|b| unseal(&b).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|c| !c.is_empty());
    Api::new(http, cookie)
}

fn session_file(data: &Path) -> PathBuf {
    data.join(FOLDER).join(SEALED)
}

/// The cookie sealed with the Windows data protection of this user, so no other account can use it.
fn seal(plain: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let opened = unsafe {
        CryptProtectData(&input, windows::core::PWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
    };
    opened.map_err(|e| Error::Refused(format!("Spotify's sign-in could not be kept: {e}")))?;
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(Some(HLOCAL(out.pbData as *mut core::ffi::c_void))) };
    Ok(bytes)
}

/// The cookie back, when this Windows user opens it.
fn unseal(sealed: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData};
    let input = CRYPT_INTEGER_BLOB { cbData: sealed.len() as u32, pbData: sealed.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let opened = unsafe { CryptUnprotectData(&input, None, None, None, None, 0, &mut out) };
    opened.map_err(|_| Error::Refused("Spotify's kept sign-in did not open; sign in again.".into()))?;
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(Some(HLOCAL(out.pbData as *mut core::ffi::c_void))) };
    Ok(bytes)
}

impl Spotify {
    /// Opens Spotify's sign-in and waits for it; `Cancelled` when the user closed it.
    pub fn sign_in(&self) -> Result<()> {
        let _one = self.signing.lock().unwrap_or_else(|e| e.into_inner());
        let shut = || Error::Refused("Spotify's sign-in window did not open.".into());
        let mut child = browser::child("--spotify-sign-in")?;
        let _leash = child.stdin.take();
        let mut said = String::new();
        child.stdout.take().ok_or_else(shut)?.read_to_string(&mut said)?;
        if !child.wait()?.success() {
            return Err(shut());
        }
        let cookie = said.trim().to_owned();
        if cookie.is_empty() {
            return Err(Error::Cancelled);
        }
        self.keep(cookie)
    }

    /// Keeps the cookie that the window handed over.
    fn keep(&self, cookie: String) -> Result<()> {
        // Kept sealed, inside the browser's folder, so that signing out deletes it with the rest.
        store::write(&session_file(&self.data), &seal(cookie.as_bytes())?)?;
        self.api.set_cookie(Some(cookie));
        let name = match self.api.gql("profileAttributes", json!({})) {
            Ok(v) => v.pointer("/me/profile/name").and_then(Value::as_str).unwrap_or("").to_owned(),
            Err(Error::NoSpotify) => {
                // With what the browser kept, or the next window would hand over the same cookie.
                self.sign_out()?;
                return Err(Error::Refused("Spotify did not accept this sign-in. Please sign in again.".into()));
            }
            Err(_) => String::new(),
        };
        self.refused.store(false, Relaxed);
        self.know(Me { signed_in: true, name })
    }

    /// Deletes all that the browser kept, the sign-in with it.
    pub fn sign_out(&self) -> Result<()> {
        self.refused.store(false, Relaxed);
        self.api.set_cookie(None);
        self.know(Me::default())?;
        if !browser::forget(&self.data.join(FOLDER)) {
            let folder = self.data.join(FOLDER);
            let why = format!("Your Spotify sign-in is still in {}. Delete that folder.", folder.display());
            return Err(Error::Refused(why));
        }
        Ok(())
    }
}

impl Spotify {
    /// One query of Spotify, once somebody is signed in. A sign-in Spotify turns away says so.
    fn ask(&self, op: &str, vars: Value) -> Result<Value> {
        if !self.signed_in() {
            return Err(Error::NoSpotify);
        }
        match self.api.gql(op, vars) {
            Ok(data) => {
                self.refused.store(false, Relaxed);
                Ok(data)
            }
            Err(Error::NoSpotify) => {
                self.refused.store(true, Relaxed);
                Err(Error::NoSpotify)
            }
            Err(e) => Err(e),
        }
    }

    /// The shelves of its home, as they are now.
    pub fn home(&self) -> Result<Vec<Shelf>> {
        let vars = json!({
            "homeEndUserIntegration": "INTEGRATION_WEB_PLAYER",
            "timeZone": "UTC",
            "sp_t": "",
            "facet": "",
            "sectionItemsLimit": 20,
            "includeEpisodeContentRatingsV2": false,
        });
        Ok(parse::home(&self.ask("home", vars)?))
    }

    /// The first playlists somebody has, for home.
    pub fn first_playlists(&self) -> Result<Vec<Card>> {
        let mut some = Library::default();
        parse::library(&self.ask("libraryV3", library_vars("Playlists", 0, 10))?, &mut some);
        Ok(some.playlists)
    }

    pub fn library(&self) -> Result<Library> {
        let mut all = Library::default();
        for filter in ["Playlists", "Albums", "Artists"] {
            let mut offset = 0;
            for _ in 0..MAX_LIBRARY {
                let data = self.ask("libraryV3", library_vars(filter, offset, 100))?;
                let (read, total) = parse::library(&data, &mut all);
                offset += read;
                if read == 0 || offset >= total {
                    break;
                }
            }
        }
        Ok(all)
    }
}

/// The library query's variables: one kind of entry at a time, `limit` entries from `offset`.
fn library_vars(filter: &str, offset: u32, limit: u32) -> Value {
    json!({
        "filters": [filter],
        "order": Value::Null,
        "textFilter": "",
        "features": ["LIKED_SONGS", "YOUR_EPISODES_V2", "PRERELEASES", "EVENTS"],
        "limit": limit,
        "offset": offset,
        "flatten": true,
        "expandedFolders": [],
        "folderUri": Value::Null,
        "includeFoldersWhenFlattening": false,
    })
}

impl Spotify {
    pub fn page(&self, kind: CardKind, id: &str) -> Result<Page> {
        self.page_from(kind, id, 0)
    }

    /// The page `id`, from its song number `from` on.
    fn page_from(&self, kind: CardKind, id: &str, from: u32) -> Result<Page> {
        if id == LIKED {
            let data = self.ask("fetchLibraryTracks", json!({"offset": from, "limit": 50}))?;
            return parse::page(CardKind::Playlist, id, from, &data);
        }
        let uri = page_uri(kind, id).ok_or_else(|| Error::Refused("Spotify does not have this page.".into()))?;
        let (op, vars) = match kind {
            CardKind::Playlist => (
                "fetchPlaylist",
                json!({"uri": uri, "offset": from, "limit": 100, "enableWatchFeedEntrypoint": false}),
            ),
            CardKind::Album if from == 0 => ("getAlbum", json!({"uri": uri, "locale": "", "offset": 0, "limit": 50})),
            CardKind::Album => ("queryAlbumTracks", json!({"uri": uri, "locale": "", "offset": from, "limit": 50})),
            CardKind::Artist => ("queryArtistOverview", json!({"uri": uri, "locale": ""})),
            CardKind::Podcast => return Err(Error::Refused("Spotify does not have this page.".into())),
        };
        parse::page(kind, id, from, &self.ask(op, vars)?)
    }

    /// The songs after those that `page` or this gave, and what asks for the ones after them.
    pub fn more(&self, token: &str) -> Result<(Vec<Track>, Option<String>)> {
        let (id, at) = token.split_once('#').ok_or(Error::Parse("a list's token"))?;
        let from: u32 = at.parse().map_err(|_| Error::Parse("a list's token"))?;
        let kind = if id.starts_with("spotify:album:") { CardKind::Album } else { CardKind::Playlist };
        let page = self.page_from(kind, id, from)?;
        Ok((page.tracks, page.more))
    }
}

/// The URI of kind `kind` and id `id`, only when the id is what it should be: ids go into queries.
fn page_uri(kind: CardKind, id: &str) -> Option<String> {
    let name = match kind {
        CardKind::Album => "album",
        CardKind::Artist => "artist",
        CardKind::Playlist => "playlist",
        CardKind::Podcast => return None,
    };
    let bare = id.strip_prefix("spotify:")?.strip_prefix(name)?.strip_prefix(':')?;
    let good = !bare.is_empty() && bare.bytes().all(|b| b.is_ascii_alphanumeric());
    good.then(|| format!("spotify:{name}:{bare}"))
}

/// The other process that signs in: hands the `sp_dc` cookie over the pipe, and ends.
pub fn window() -> windows::core::Result<()> {
    let paths = Paths::from_env();
    let settings: Settings = read_json(&paths.settings());
    browser::sign_in(START, &paths.data.join(FOLDER), usable_proxy(&settings.proxy).0, |page, window| {
        if !browser::address(Some(page)).starts_with(SITE) {
            return Ok(());
        }
        browser::cookies(page, SITE, move |all| {
            let cookie = all.iter().find(|(name, value)| name == SESSION && !value.is_empty()).map(|(_, v)| v.clone());
            if let Some(value) = cookie {
                let _ = std::io::stdout().write_all(value.as_bytes());
                let _ = unsafe { DestroyWindow(window) };
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testserver::{Resp, TestServer};
    use std::path::Path;

    /// A Spotify that believes somebody is signed in, and asks `base` instead of the internet.
    fn signed_in_at(data: &Path, base: &str) -> Spotify {
        let api = Api::with(Http::new(None).unwrap(), Some("cookie".into()), api::Endpoints::at(base));
        Spotify {
            data: data.into(),
            me: Mutex::new(Me::default()),
            refused: AtomicBool::new(false),
            api: Arc::new(api),
            signing: Mutex::new(()),
        }
    }

    #[test]
    fn only_real_ids_become_uris() {
        let id = "spotify:playlist:37i9dQZF1DX4o1oenSJRJd";
        assert_eq!(page_uri(CardKind::Playlist, id).as_deref(), Some(id));
        let album = "spotify:album:4aawyAB9vmqN3uQ7FjRGTy";
        assert_eq!(page_uri(CardKind::Album, album).as_deref(), Some(album));
        let artist = "spotify:artist:06HL4z0CvFAxyc27GXpf02";
        assert_eq!(page_uri(CardKind::Artist, artist).as_deref(), Some(artist));
        for bad in
            ["spotify:playlist:../../logout", "spotify:album:a", "spotify:playlist:", "PL123", "spotify:playlist:a?b=c"]
        {
            assert!(page_uri(CardKind::Playlist, bad).is_none(), "{bad}");
        }
        assert!(page_uri(CardKind::Podcast, "spotify:show:s").is_none());
    }

    #[test]
    fn nothing_is_asked_until_somebody_signs_in() {
        let d = tempfile::tempdir().unwrap();
        let s = Spotify::open(d.path());
        assert!(!s.signed_in());
        assert!(matches!(s.home(), Err(Error::NoSpotify)));
        assert!(matches!(s.page(CardKind::Playlist, "spotify:playlist:p"), Err(Error::NoSpotify)));
        assert!(!d.path().join(FOLDER).exists());
    }

    #[test]
    fn a_kept_session_is_sealed_and_signing_out_leaves_nothing_behind() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(FOLDER)).unwrap();
        let cookie = "the-cookie-value-0123456789";
        let sealed = seal(cookie.as_bytes()).unwrap();
        assert!(!sealed.windows(cookie.len()).any(|w| w == cookie.as_bytes()), "the cookie was kept plainly");
        assert_eq!(unseal(&sealed).unwrap(), cookie.as_bytes());
        std::fs::write(session_file(d.path()), &sealed).unwrap();
        let s = Spotify::open(d.path());
        assert!(s.signed_in());
        s.know(Me { signed_in: true, name: "Ann".into() }).unwrap();
        let again = Spotify::open(d.path());
        assert_eq!((again.signed_in(), &*again.name()), (true, "Ann"));
        again.sign_out().unwrap();
        assert!(!d.path().join(FOLDER).exists() && !Spotify::open(d.path()).signed_in());
        assert!(!std::fs::read_to_string(d.path().join("spotify.json")).unwrap().contains("Ann"));
    }

    /// Spotify sends the token call of a cookie it does not accept elsewhere.
    fn turned_away(status: u16) -> TestServer {
        TestServer::start(move |r| match r.path.split('?').next() {
            Some("/api/token") => Resp::new(status, ""),
            Some("/api/server-time") => Resp::json(&json!({"serverTime": 59})),
            _ => Resp::new(404, ""),
        })
    }

    #[test]
    fn a_sign_in_that_ended_asks_for_a_new_one() {
        let (srv, d) = (turned_away(302), tempfile::tempdir().unwrap());
        let s = signed_in_at(d.path(), &srv.base);
        assert!(matches!(s.home(), Err(Error::NoSpotify)));
        assert!(s.refused() && s.signed_in());
    }

    #[test]
    fn a_new_sign_in_that_spotify_refuses_is_not_kept() {
        let (srv, d) = (turned_away(302), tempfile::tempdir().unwrap());
        let s = signed_in_at(d.path(), &srv.base);
        assert!(matches!(s.keep("new".into()), Err(Error::Refused(_))));
        assert!(!s.signed_in() && !s.refused());
        assert!(!d.path().join(FOLDER).exists() && !s.me.lock().unwrap().signed_in);
    }

    #[test]
    fn a_new_sign_in_stays_when_spotify_only_has_trouble() {
        let (srv, d) = (turned_away(503), tempfile::tempdir().unwrap());
        let s = signed_in_at(d.path(), &srv.base);
        s.keep("new".into()).unwrap();
        assert!(s.signed_in() && session_file(d.path()).exists());
        let why = s.home().unwrap_err();
        assert!(why.retryable() && why.to_string().starts_with("Spotify answered HTTP 503"), "{why}");
        assert!(!s.refused());
    }

    /// A stand-in Spotify: the clock, the secret, the token, and then each query's answer.
    fn spotify_at(answers: impl Fn(&str, &Value) -> Option<Value> + Send + Sync + 'static) -> TestServer {
        TestServer::start(move |r| {
            if r.path.starts_with("/api/server-time") {
                return Resp::json(&json!({"serverTime": 59}));
            }
            if r.path.starts_with("/nuances.json") {
                return Resp::json(&json!([{"s": "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", "v": 61}]));
            }
            if r.path.starts_with("/api/token") {
                return Resp::json(&json!({
                    "accessToken": "T",
                    "accessTokenExpirationTimestampMs": 4_000_000_000_000i64,
                }));
            }
            let body = r.json();
            let op = body["operationName"].as_str().unwrap_or("").to_string();
            match answers(&op, &body["variables"]) {
                Some(answer) => Resp::json(&json!({"data": answer})),
                None => Resp::new(404, ""),
            }
        })
    }

    #[test]
    fn home_is_asked_of_spotify_with_the_web_players_options() {
        let srv = spotify_at(|op, _| match op {
            "home" => Some(json!({"home": {"sectionContainer": {"sections": {"items": []}}}})),
            _ => None,
        });
        let d = tempfile::tempdir().unwrap();
        let s = signed_in_at(d.path(), &srv.base);
        assert!(s.home().unwrap().is_empty());
        let gql = srv.requests("/pathfinder");
        assert_eq!(gql.len(), 1);
        let body = gql[0].json();
        assert_eq!(body["operationName"], json!("home"));
        assert_eq!(body["variables"]["homeEndUserIntegration"], json!("INTEGRATION_WEB_PLAYER"));
        assert_eq!(body["variables"]["sectionItemsLimit"], json!(20));
        assert_eq!(body["extensions"]["persistedQuery"]["version"], json!(1));
        assert_eq!(gql[0].headers.get("authorization").map(String::as_str), Some("Bearer T"));
    }

    #[test]
    fn a_playlist_page_and_the_next_part_go_straight_to_spotify() {
        let srv = spotify_at(|op, _| match op {
            "fetchPlaylist" => {
                let item = json!({"itemV2": {"data": {
                    "uri": "spotify:track:t1",
                    "name": "Song",
                    "trackDuration": {"totalMilliseconds": 200_600},
                    "artists": {"items": [{"profile": {"name": "Ann"}}]},
                }}});
                Some(json!({"playlistV2": {"__typename": "Playlist", "name": "Mix",
                    "content": {"totalCount": 120, "items": [item]}}}))
            }
            _ => None,
        });
        let d = tempfile::tempdir().unwrap();
        let s = signed_in_at(d.path(), &srv.base);
        let page = s.page(CardKind::Playlist, "spotify:playlist:p").unwrap();
        assert_eq!((&*page.title, page.tracks.len()), ("Mix", 1));
        assert_eq!(page.more.as_deref(), Some("spotify:playlist:p#1"));
        let (tracks, more) = s.more("spotify:playlist:p#1").unwrap();
        assert_eq!((tracks.len(), more.as_deref()), (1, Some("spotify:playlist:p#2")));
        let gql = srv.requests("/pathfinder");
        assert_eq!(gql.len(), 2);
        let first = gql[0].json();
        assert_eq!(first["operationName"], json!("fetchPlaylist"));
        assert_eq!(
            first["variables"],
            json!({"uri": "spotify:playlist:p", "offset": 0, "limit": 100, "enableWatchFeedEntrypoint": false})
        );
        assert_eq!(gql[1].json()["variables"]["offset"], json!(1));
        assert_eq!(gql[0].headers.get("authorization").map(String::as_str), Some("Bearer T"));
        assert_eq!(srv.count("/api/token"), 1, "the token is asked for once");
    }

    #[test]
    fn the_library_asks_each_kind_of_entry_of_spotify() {
        let srv = spotify_at(|op, vars| match op {
            "libraryV3" => {
                let filter = vars["filters"][0].as_str().unwrap_or("");
                let items = match filter {
                    "Playlists" => vec![
                        json!({"item": {"data": {"uri": "spotify:playlist:p", "name": "P",
                            "ownerV2": {"data": {"name": "Ann"}}}}}),
                        json!({"item": {"data": {"uri": LIKED, "name": "Liked Songs"}}}),
                    ],
                    "Albums" => vec![json!({"item": {"data": {"uri": "spotify:album:a", "name": "A",
                        "date": {"year": 1999}, "artists": {"items": [{"profile": {"name": "Ann"}}]}}}})],
                    _ => vec![json!({"item": {"data": {"uri": "spotify:artist:r", "profile": {"name": "Bo"}}}})],
                };
                Some(json!({"me": {"libraryV3": {"totalCount": items.len(), "items": items}}}))
            }
            _ => None,
        });
        let d = tempfile::tempdir().unwrap();
        let s = signed_in_at(d.path(), &srv.base);
        let lib = s.library().unwrap();
        assert_eq!(lib.playlists.len(), 2);
        assert_eq!(&*lib.playlists[0].id, LIKED, "liked songs come first");
        assert_eq!(&*lib.playlists[1].subtitle, "Ann");
        assert_eq!((lib.albums.len(), lib.artists.len()), (1, 1));
        assert_eq!((&*lib.albums[0].title, &*lib.albums[0].subtitle), ("A", "Ann"));
        let asked: Vec<String> = srv
            .requests("/pathfinder")
            .iter()
            .map(|r| r.json()["variables"]["filters"][0].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(asked, ["Playlists", "Albums", "Artists"]);
    }
}





