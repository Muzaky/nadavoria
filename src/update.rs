//! Newer versions of the app: asks GitHub for one, and puts it in the place of the running program.

#[cfg(windows)]
use std::{ffi::OsStr, io::Write, os::windows::ffi::OsStrExt};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

use serde::Deserialize;
#[cfg(windows)]
use windows::{
    Win32::{
        Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
        System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW},
    },
    core::HSTRING,
};

use crate::{
    error::{Error, Result},
    net::{DAMAGED, Http},
};

/// By the repository's number: after a change of name, somebody else could take the old one.
const LATEST: &str = "https://api.github.com/repositories/1510112410/releases/latest";
pub(crate) const FILES: &str = "https://github.com/";
/// How much is kept of the text of a release, and how much of that shows, in characters and in lines.
const MAX_NOTES: usize = 10_000;
const MAX_NEWS: (usize, usize) = (1500, 30);
const PROGRAM: &str = if cfg!(windows) { "nadavoria.exe" } else { "nadavoria.apk" };
#[cfg(windows)]
/// Where installer/nadavoria.iss has Windows list the app.
const LISTED: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{6E0B7C53-3F0B-4C8E-9C1C-6C1B8B0C6B1A}_is1";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// What is new, to read.
    pub page: String,
    /// The text of that page, in Markdown. Anything may be in it: `news` makes it fit to show.
    pub notes: String,
    pub(crate) url: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// When GitHub is asked for a newer version, and when one that it has is offered. By the clock on the wall:
/// the other one stands still while a phone sleeps.
#[derive(Clone, Copy, Default)]
pub struct Watch {
    tried: Option<SystemTime>,
    /// How often in a row GitHub did not answer.
    failed: u32,
    /// Since when the user knows of the version and does not want to hear of it.
    quiet: Option<SystemTime>,
}

const MINUTE: Duration = Duration::from_secs(60);
pub const DAY: Duration = Duration::from_secs(24 * 3600);

impl Watch {
    pub fn tried(&mut self, answered: bool, now: SystemTime) {
        self.tried = Some(now);
        self.failed = if answered { 0 } else { self.failed + 1 };
    }

    /// How long after a try the next one comes by itself.
    pub fn wait(&self) -> Duration {
        match self.failed {
            0 => DAY,
            n => (MINUTE * (1 << (n - 1).min(11))).min(DAY),
        }
    }

    /// Whether to ask as the app comes to the front. The first try is not for this to make.
    pub fn due(&self, now: SystemTime) -> bool {
        let pause = if self.failed == 0 { 15 * MINUTE } else { MINUTE };
        self.tried.is_some_and(|at| over(at, pause, now))
    }

    /// The user said "Later", or was told in Settings.
    pub fn hush(&mut self, now: SystemTime) {
        self.quiet = Some(now);
    }

    /// Whether to offer the version that was found; `new` if it was not known before.
    pub fn offers(&mut self, new: bool, now: SystemTime) -> bool {
        if new || self.quiet.is_some_and(|since| over(since, DAY, now)) {
            self.quiet = None;
        }
        self.quiet.is_none()
    }
}

/// Whether `pause` is over since `at`. It is when the clock was set back, too.
fn over(at: SystemTime, pause: Duration, now: SystemTime) -> bool {
    now.duration_since(at).map_or(true, |gone| gone >= pause)
}

/// What a release says is new, as plain lines, and whether each is an item of a list. How to install it is left out.
pub fn news(notes: &str) -> Vec<(bool, String)> {
    let (mut all, (mut left, lines), mut code) = (vec![], MAX_NEWS, false);
    for line in notes.lines().map(str::trim) {
        let words = line.trim_start_matches('#').trim_start();
        if line.starts_with('#') && words.to_lowercase().starts_with("install") {
            break;
        }
        if line.starts_with("```") {
            code = !code;
            continue;
        }
        let item = ["- ", "* ", "+ "].iter().find_map(|mark| words.strip_prefix(mark));
        let text = plain(item.unwrap_or(words));
        if code || text.chars().all(|c| c == '-') {
            continue;
        }
        let long = text.chars().count();
        if long > left {
            let some: String = text.chars().take(left).collect();
            all.push((item.is_some(), format!("{}…", some.trim_end())));
            break;
        }
        left -= long;
        all.push((item.is_some(), text));
        if all.len() == lines {
            break;
        }
    }
    all
}

/// A line without its Markdown, its tags, and what would turn its letters around.
fn plain(line: &str) -> String {
    let (mut out, mut rest) = (String::new(), line);
    while let Some(c) = rest.chars().next() {
        // Of a link the words stay, of a picture nothing.
        let picture = rest.starts_with("![");
        if (c == '[' || picture)
            && let Some((words, after)) = rest[if picture { 2 } else { 1 }..].split_once("](")
            && !words.contains('[')
            && let Some((_, after)) = after.split_once(')')
        {
            if !picture {
                out += &plain(words);
            }
            rest = after;
            continue;
        }
        if c == '<'
            && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
            && let Some((_, after)) = rest.split_once('>')
        {
            rest = after;
            continue;
        }
        rest = &rest[c.len_utf8()..];
        let turns = matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if !matches!(c, '*' | '`') && !turns && !c.is_control() {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// All that GitHub is told when asked for a release.
pub(crate) fn headers() -> [(&'static str, String); 2] {
    [("User-Agent", "Nadavoria".into()), ("Accept", "application/vnd.github+json".into())]
}

/// The newest release, if it is newer than this program.
pub fn newer(http: &Http) -> Result<Option<Release>> {
    let r = latest(http, LATEST, PROGRAM)?;
    Ok(is_newer(&r.version, env!("CARGO_PKG_VERSION"))?.then_some(r))
}

/// The newest release at `from`, with the program that is called `name` there.
pub(crate) fn latest(http: &Http, from: &str, name: &str) -> Result<Release> {
    match http.get(from, &headers(), 1 << 20)? {
        (200, body) => read(&body, name),
        (status, _) => Err(Error::Http(status)),
    }
}

fn is_newer(version: &str, ours: &str) -> Result<bool> {
    Ok(numbers(version).ok_or(Error::Parse("version"))? > numbers(ours).ok_or(Error::Parse("version"))?)
}

fn read(body: &[u8], name: &str) -> Result<Release> {
    #[derive(Deserialize)]
    struct Answer {
        tag_name: String,
        html_url: String,
        body: Option<String>,
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        size: u64,
        digest: Option<String>,
    }
    let a: Answer = serde_json::from_slice(body).map_err(|_| Error::Parse("release"))?;
    let version = a.tag_name.trim_start_matches('v');
    let file = a.assets.into_iter().find(|f| f.name == name).ok_or(Error::Parse("no program"))?;
    let sha256 = file.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).ok_or(Error::Parse("no checksum"))?;
    if !file.browser_download_url.starts_with(FILES) || !a.html_url.starts_with(FILES) {
        return Err(Error::Parse("address"));
    }
    Ok(Release {
        version: version.into(),
        sha256: sha256.to_lowercase(),
        page: a.html_url,
        notes: a.body.unwrap_or_default().chars().take(MAX_NOTES).collect(),
        url: file.browser_download_url,
        size: file.size,
    })
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let all: Option<Vec<u32>> = version.split('.').map(|n| n.parse().ok()).collect();
    all?.try_into().ok()
}

/// Where a phone keeps the download, in the app's own folder.
const DOWNLOADED: &str = "update.apk";

#[cfg(not(windows))]
/// Downloads `r` and hands it to Android, which asks the user and installs it.
pub fn install(http: &Http, r: &Release, data: &Path, progress: impl FnMut(f32)) -> Result<()> {
    hand_over(http, r, data, progress, crate::os::install)
}

/// The phone's install, apart from the system's part so that it is tested on Windows, too.
#[cfg(any(not(windows), test))]
fn hand_over(
    http: &Http,
    r: &Release,
    data: &Path,
    progress: impl FnMut(f32),
    system: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let apk = data.join(DOWNLOADED);
    fs::write(&apk, fetch(http, r, progress)?)?;
    system(&apk)
}

#[cfg(windows)]
/// Downloads `r` and puts it where this program is. It runs from the next start on.
pub fn install(http: &Http, r: &Release, _data: &Path, progress: impl FnMut(f32)) -> Result<()> {
    let exe = std::env::current_exe()?;
    let program = fetch(http, r, progress)?;
    replace(&exe, &program)?;
    list(&exe, &r.version);
    Ok(())
}

pub(crate) fn fetch(http: &Http, r: &Release, progress: impl FnMut(f32)) -> Result<Vec<u8>> {
    let program = http.download(&r.url, r.size, progress)?;
    if sha256(&program)? != r.sha256 {
        return Err(Error::Refused(DAMAGED.into()));
    }
    Ok(program)
}

#[cfg(windows)]
/// Windows lets a running program be renamed, though not overwritten.
fn replace(exe: &Path, program: &[u8]) -> Result<()> {
    let (new, old) = (exe.with_extension("new.exe"), exe.with_extension("old.exe"));
    let write = || {
        let mut f = fs::File::create(&new)?;
        f.write_all(program)?;
        f.sync_all()
    };
    let put = write().and_then(|()| {
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old)?;
        fs::rename(&new, exe).inspect_err(|_| drop(fs::rename(&old, exe)))
    });
    put.map_err(|e| {
        let _ = fs::remove_file(&new);
        e.into()
    })
}

/// Removes what the last update left behind.
pub fn tidy(data: &Path) {
    // Android has read it long before the app starts again.
    let _ = fs::remove_file(data.join(DOWNLOADED));
    if let Ok(exe) = std::env::current_exe() {
        let _ = fs::remove_file(exe.with_extension("old.exe"));
    }
}

#[cfg(not(windows))]
pub(crate) fn sha256(bytes: &[u8]) -> Result<String> {
    let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
    Ok(hash.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
pub(crate) fn sha256(bytes: &[u8]) -> Result<String> {
    let mut hash = [0; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut hash) };
    status.ok().map_err(|e| Error::Io(std::io::Error::other(e)))?;
    Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
/// Tells Windows' list of installed apps the version, if this is the copy that was installed.
fn list(exe: &Path, version: &str) {
    let key = HSTRING::from(LISTED);
    let mut folder = [0u16; 1024];
    let mut size = size_of_val(&folder) as u32;
    let (name, out) = (HSTRING::from("InstallLocation"), Some(folder.as_mut_ptr().cast()));
    let found = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, out, Some(&mut size)) };
    let folder = String::from_utf16_lossy(&folder[..(size as usize / 2).saturating_sub(1).min(1024)]);
    if found.is_err() || exe.parent() != Some(Path::new(folder.trim_end_matches('\\'))) {
        return;
    }
    for (name, value) in
        [("DisplayVersion", version.to_string()), ("DisplayName", format!("Nadavoria version {version}"))]
    {
        let text: Vec<u16> = OsStr::new(&value).encode_wide().chain([0]).collect();
        let (name, bytes) = (HSTRING::from(name), text.len() as u32 * 2);
        let set =
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, REG_SZ.0, Some(text.as_ptr().cast()), bytes) };
        if set.is_err() {
            crate::log::line(&format!("the list of apps keeps the old version: {set:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testserver::{Resp, TestServer};

    fn answer(tag: &str, url: &str, digest: serde_json::Value) -> Vec<u8> {
        serde_json::json!({
            "tag_name": tag,
            "html_url": "https://github.com/a/b/releases/tag/x",
            "body": null,
            "assets": [
                {"name": "nadavoria-setup.exe", "browser_download_url": "https://github.com/no", "size": 1, "digest": null},
                {"name": "nadavoria.exe", "browser_download_url": url, "size": 2, "digest": digest},
            ],
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn only_a_newer_version_is_offered() {
        let get = |tag| read(&answer(tag, "https://github.com/yes", "sha256:AB".into()), PROGRAM).unwrap();
        let newer = |tag| is_newer(&get(tag).version, "0.1.9");
        assert!(!newer("v0.1.9").unwrap() && !newer("v0.1.8").unwrap());
        assert!(newer("v0.1.10").unwrap() && newer("v1.0.0").unwrap());
        assert!(newer("nightly").is_err());
        let r = get("v0.1.10");
        assert_eq!((&*r.version, &*r.url, &*r.sha256), ("0.1.10", "https://github.com/yes", "ab"));
    }

    #[test]
    fn opening_the_app_again_asks_again() {
        let (mut w, start) = (Watch::default(), SystemTime::now());
        assert!(!w.due(start), "the start asks by itself");
        w.tried(true, start);
        assert!(!w.due(start + MINUTE), "not at each glance");
        assert!(w.due(start + 15 * MINUTE));
        assert!(w.due(start - 60 * MINUTE), "the clock was set back");
        assert_eq!(w.wait(), DAY);
    }

    #[test]
    fn a_try_that_failed_is_made_again_soon() {
        let (mut w, start) = (Watch::default(), SystemTime::now());
        let mut fail = || {
            w.tried(false, start);
            w.wait().as_secs() / 60
        };
        assert_eq!([fail(), fail(), fail(), fail()], [1, 2, 4, 8]);
        (0..100).for_each(|_| _ = fail());
        assert_eq!(w.wait(), DAY, "at last as seldom as ever");
        assert!(!w.due(start) && w.due(start + MINUTE));
        w.tried(true, start);
        assert_eq!(w.wait(), DAY);
        w.tried(false, start);
        assert_eq!(w.wait(), MINUTE);
    }

    #[test]
    fn later_is_a_day_later_or_the_next_version() {
        let (mut w, start) = (Watch::default(), SystemTime::now());
        assert!(w.offers(true, start));
        w.hush(start);
        assert!(!w.offers(false, start + 60 * MINUTE));
        assert!(w.offers(false, start + DAY));
        w.hush(start);
        assert!(w.offers(true, start + MINUTE), "another version");
        assert!(w.offers(false, start + 2 * MINUTE), "nobody said later to this one");
    }

    #[test]
    fn news_are_plain_and_end_before_how_to_install() {
        let notes = "Play it **together**.\r\n\r\n## New\r\n- **Rooms:** press <kbd>G</kbd>, see [the `docs`](https://x.example/a).\r\n\
            * ![a picture](https://x.example/b.png)\r\n* 2 < 3 [sic]\u{202e}\u{7}\r\n---\r\n```\r\nab12  file\r\n```\r\n\
            ## Install or update on Windows\r\n- Click **Update**";
        let news_of = |notes: &str| news(notes).into_iter().map(|(i, t)| format!("{}{t}", if i { "• " } else { "" }));
        assert_eq!(
            news_of(notes).collect::<Vec<_>>(),
            ["Play it together.", "New", "• Rooms: press G, see the docs.", "• 2 < 3 [sic]"]
        );
        assert!(news("").is_empty() && news("\n \n## Install\nx").is_empty());
    }

    #[test]
    fn long_news_are_cut() {
        let long = news(&"é".repeat(5000));
        assert_eq!((long.len(), long[0].1.chars().count()), (1, MAX_NEWS.0 + 1));
        assert!(long[0].1.ends_with('…'));
        assert_eq!(news(&"- a\n".repeat(500)).len(), MAX_NEWS.1);
        for odd in ["[", "[a](", "![", "<b", "**", "[](x)", "<", "# ", "[[a](b)](c)"] {
            news(odd);
        }
        let mut a: serde_json::Value =
            serde_json::from_slice(&answer("v1.0.0", "https://github.com/yes", "sha256:ab".into())).unwrap();
        a["body"] = "x".repeat(200_000).into();
        assert_eq!(read(a.to_string().as_bytes(), PROGRAM).unwrap().notes.len(), MAX_NOTES);
    }

    #[test]
    fn a_program_without_checksum_or_from_elsewhere_is_not_taken() {
        assert!(read(&answer("v9.0.0", "https://github.com/yes", serde_json::Value::Null), PROGRAM).is_err());
        assert!(read(&answer("v9.0.0", "https://github.com.evil.example/x", "sha256:ab".into()), PROGRAM).is_err());
    }

    #[test]
    fn sha256_is_right() {
        assert_eq!(sha256(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn the_program_is_replaced_or_stays() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("nadavoria.exe");
        fs::write(&exe, "one").unwrap();
        fs::write(d.path().join("nadavoria.old.exe"), "zero").unwrap();
        replace(&exe, b"two").unwrap();
        let text = |name: &str| fs::read_to_string(d.path().join(name)).unwrap();
        assert_eq!((text("nadavoria.exe"), text("nadavoria.old.exe")), ("two".into(), "one".into()));
        assert!(!d.path().join("nadavoria.new.exe").exists());

        // Something is in the way of the old one, so nothing may change.
        fs::remove_file(d.path().join("nadavoria.old.exe")).unwrap();
        fs::create_dir(d.path().join("nadavoria.old.exe")).unwrap();
        fs::write(d.path().join("nadavoria.old.exe/x"), "").unwrap();
        assert!(replace(&exe, b"three").is_err());
        assert_eq!(text("nadavoria.exe"), "two");
        assert!(!d.path().join("nadavoria.new.exe").exists());
    }

    #[test]
    fn a_phone_hands_over_only_what_has_the_releases_checksum() {
        let files = TestServer::start(|_| Resp::new(200, "apk"));
        let http = Http::new(None).unwrap();
        let d = tempfile::tempdir().unwrap();
        let mut r = Release { url: files.base.clone(), size: 3, ..release() };
        let mut handed = None;
        hand_over(
            &http,
            &r,
            d.path(),
            |_| (),
            |apk| {
                handed = Some(fs::read_to_string(apk)?);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(handed.as_deref(), Some("apk"));
        tidy(d.path());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0, "gone at the next start");

        r.sha256 = "00".into();
        assert!(hand_over(&http, &r, d.path(), |_| (), |_| panic!("handed over")).is_err());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
    }

    fn release() -> Release {
        Release {
            version: String::new(),
            page: String::new(),
            notes: String::new(),
            url: String::new(),
            size: 0,
            sha256: sha256(b"apk").unwrap(),
        }
    }

    #[test]
    fn a_download_follows_and_tells_how_far_it_is() {
        let files = TestServer::start(|_| Resp::new(200, vec![7u8; 300_000]));
        let to = files.base.clone();
        let s = TestServer::start(move |_| {
            let mut r = Resp::new(302, "");
            r.headers.push(("Location".into(), to.clone()));
            r
        });
        let (http, mut told) = (Http::new(None).unwrap(), vec![]);
        assert_eq!(http.download(&s.base, 300_000, |p| told.push(p)).unwrap().len(), 300_000);
        assert!(told.is_sorted() && told.last() == Some(&1.0), "{told:?}");
        assert!(http.download(&s.base, 1000, |_| ()).is_err(), "too large");
    }
}
