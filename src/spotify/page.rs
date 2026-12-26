//! The process that reads Spotify: its own web player, in a window that nobody sees. A line in asks for
//! something, a line out answers. It ends with the app, or when nothing was asked for a while.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io::{BufRead, Write},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler, CallDevToolsProtocolMethodCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED, ICoreWebView2, ICoreWebView2_8,
    },
    NavigationCompletedEventHandler, WebMessageReceivedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{DestroyWindow, PostMessageW, PostQuitMessage, SetTimer, WM_APP, WM_TIMER},
    },
    core::{BOOL, HSTRING, Interface, PWSTR},
};

use super::{FOLDER, SITE};
use crate::{
    browser,
    net::usable_proxy,
    store::{Paths, Settings, read_json},
};

/// As large as a window of a browser, so that the page is laid out in full.
const SIZE: (i32, i32) = (1100, 900);
const TOO_LONG: Duration = Duration::from_secs(25);
const BRIEF: Duration = Duration::from_secs(6);
/// A browser needs some 350 MB; starting it again takes 3 seconds.
const IDLE: Duration = Duration::from_secs(15);
/// What the page loads and nobody sees or needs: pictures, letters and those who count visitors.
const NEEDLESS: [&str; 13] = [
    "*.woff*",
    "*.mp4*",
    "*i.scdn.co*",
    "*mosaic.scdn.co*",
    "*image-cdn*",
    "*pickasso*",
    "*googletagmanager.com*",
    "*google-analytics.com*",
    "*analytics.google.com*",
    "*scorecardresearch.com*",
    "*fastly-insights.com*",
    "*ingest.sentry.io*",
    "*cookielaw.org*",
];
/// The cookie that says somebody is signed in.
const SESSION: &str = "sp_dc";

/// What the app asks for: a kind of answer that a page gets.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub url: String,
    pub kind: String,
    /// What the page is about; empty when there is only one of it.
    pub uri: String,
    pub offset: u32,
    /// Not what the page was answered earlier.
    pub fresh: bool,
    /// Nice to have, but not worth a long wait.
    pub brief: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    /// `null` when there was none.
    pub data: Value,
    pub signed_in: bool,
    pub name: String,
    pub offline: bool,
}

struct Reader {
    page: ICoreWebView2,
    /// The page that is open, and what it was answered so far.
    url: String,
    seen: HashMap<String, Value>,
    waiting: VecDeque<Job>,
    job: Option<(Job, Instant)>,
    used: Instant,
}

thread_local!(static READER: RefCell<Option<Reader>> = const { RefCell::new(None) });

fn with(f: impl FnOnce(&mut Reader)) {
    READER.with_borrow_mut(|r| r.as_mut().map(f));
}

impl Reader {
    fn next(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(job) = self.waiting.pop_front() else { return };
        self.used = Instant::now();
        let here = job.url == self.url && !job.fresh;
        self.job = Some((job.clone(), Instant::now()));
        if !here {
            self.seen.clear();
            self.url = job.url.clone();
            if if job.fresh { self.open_anew() } else { self.open() }.is_err() {
                self.answer(Value::Null, false);
            }
        } else if self.seen.contains_key(&job.kind) {
            self.there();
        }
    }

    fn open(&self) -> windows::core::Result<()> {
        unsafe { self.page.Navigate(&HSTRING::from(&self.url)) }
    }

    /// With what the page kept from the last time it shows home without asking for it, and there would be
    /// nothing to read. Cookies stay, and with them the sign-in.
    fn open_anew(&self) -> windows::core::Result<()> {
        let what = json!({
            "origin": SITE.trim_end_matches('/'),
            "storageTypes": "service_workers,cache_storage,indexeddb,local_storage",
        });
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| {
            with(|r| {
                if r.open().is_err() {
                    r.answer(Value::Null, false);
                }
            });
            Ok(())
        }));
        let (method, what) = (HSTRING::from("Storage.clearDataForOrigin"), HSTRING::from(what.to_string()));
        unsafe { self.page.CallDevToolsProtocolMethod(&method, &what, &done) }
    }

    /// The page has the start of what is asked for.
    fn there(&mut self) {
        let Some((job, _)) = &self.job else { return };
        if job.offset == 0 {
            let data = self.seen.get(&job.kind).cloned().unwrap_or_default();
            return self.answer(data, false);
        }
        let more = json!({"kind": job.kind, "offset": job.offset}).to_string();
        if unsafe { self.page.PostWebMessageAsJson(&HSTRING::from(more)) }.is_err() {
            self.answer(Value::Null, false);
        }
    }

    fn told(&mut self, mut m: Value) {
        let (kind, uri) = (m["kind"].as_str().unwrap_or("").to_string(), m["uri"].as_str().unwrap_or("").to_string());
        let (offset, data) = (m["offset"].as_u64().unwrap_or(0), m["data"].take());
        let wanted = |j: &Job| j.kind == kind && (j.uri.is_empty() || j.uri == uri);
        let job = self.job.as_ref().map(|(j, _)| j).filter(|j| wanted(j)).cloned();
        if offset == 0 {
            // A playlist's page asks about others, too.
            if job.is_some() || matches!(&*kind, "home" | "library" | "who" | "liked") {
                self.seen.insert(kind, data);
            }
            if job.is_some() {
                self.there();
            }
        } else if job.is_some_and(|j| u64::from(j.offset) == offset) {
            self.answer(data, false);
        }
    }

    fn answer(&mut self, data: Value, offline: bool) {
        self.job = None;
        if data.is_null() {
            // The next one starts from the beginning.
            self.url.clear();
        }
        let name = self.seen.get("who").and_then(|w| w.pointer("/me/profile/name")).and_then(Value::as_str);
        let mut answer = Answer { data, offline, name: name.unwrap_or_default().into(), signed_in: false };
        let told = browser::cookies(&self.page, SITE, move |all| {
            answer.signed_in = signed_in(&all);
            say(&answer);
            with(Reader::next);
        });
        if told.is_err() {
            say(&Answer::default());
        }
    }

    fn look(&mut self) {
        if self.job.as_ref().is_some_and(|(j, since)| since.elapsed() > if j.brief { BRIEF } else { TOO_LONG }) {
            self.answer(Value::Null, false);
        }
        if self.job.is_none() && self.waiting.is_empty() && self.used.elapsed() > IDLE {
            unsafe { PostQuitMessage(0) };
        }
    }
}

pub fn signed_in(cookies: &[(String, String)]) -> bool {
    cookies.iter().any(|(name, value)| name == SESSION && !value.is_empty())
}

fn say(a: &Answer) {
    let mut out = std::io::stdout().lock();
    let line = serde_json::to_string(a).unwrap_or_default();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

pub fn serve() -> windows::core::Result<()> {
    let paths = Paths::from_env();
    let settings: Settings = read_json(&paths.settings());
    let proxy = usable_proxy(&settings.proxy).0;
    let (window, page) = browser::open("Nadavoria", SIZE, false, &paths.data.join(FOLDER), proxy)?;
    unsafe {
        let _ = page.cast::<ICoreWebView2_8>().and_then(|p| p.SetIsMuted(true));
        let mut token = 0;
        let told = WebMessageReceivedEventHandler::create(Box::new(|_, args| {
            let Some(args) = args else { return Ok(()) };
            let (mut from, mut text) = (PWSTR::null(), PWSTR::null());
            args.Source(&mut from)?;
            args.WebMessageAsJson(&mut text)?;
            let (from, text) = (take_pwstr(from), take_pwstr(text));
            if from.starts_with(SITE)
                && let Ok(m) = serde_json::from_str(&text)
            {
                with(|r| r.told(m));
            }
            Ok(())
        }));
        page.add_WebMessageReceived(&told, &mut token)?;
        let done = NavigationCompletedEventHandler::create(Box::new(|_, args| {
            let (mut fine, mut why) = (BOOL(1), COREWEBVIEW2_WEB_ERROR_STATUS::default());
            if let Some(a) = args {
                a.IsSuccess(&mut fine)?;
                a.WebErrorStatus(&mut why)?;
            }
            // One that was given up for the next page is no trouble.
            if !fine.as_bool() && why != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                with(|r| {
                    if r.job.is_some() {
                        r.answer(Value::Null, true);
                    }
                });
            }
            Ok(())
        }));
        page.add_NavigationCompleted(&done, &mut token)?;
        for (method, what) in [("Network.enable", json!({})), ("Network.setBlockedURLs", json!({"urls": NEEDLESS}))] {
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            // Without it the page is only larger.
            let _ = page.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(what.to_string()), &done);
        }
        // The page may only be opened once the script is in its place.
        let ready = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| {
            with(Reader::next);
            Ok(())
        }));
        page.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(include_str!("page.js")), &ready)?;
        SetTimer(Some(window), 1, 1000, None);
    }
    let (tell, jobs) = std::sync::mpsc::channel::<Job>();
    let to = window.0 as usize;
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Some(job) = line.ok().and_then(|l| serde_json::from_str(&l).ok()) else { break };
            let _ = tell.send(job);
            let window = windows::Win32::Foundation::HWND(std::ptr::with_exposed_provenance_mut(to));
            let _ = unsafe { PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0)) };
        }
        std::process::exit(0);
    });
    let started = Instant::now();
    let (url, seen, waiting) = (String::new(), HashMap::new(), VecDeque::new());
    READER.set(Some(Reader { page, url, seen, waiting, job: None, used: started }));
    browser::run(|m| match m.message {
        WM_APP => {
            with(|r| r.waiting.extend(jobs.try_iter()));
            with(Reader::next);
        }
        WM_TIMER if m.hwnd == window => with(Reader::look),
        _ => {}
    });
    READER.set(None);
    let _ = unsafe { DestroyWindow(window) };
    Ok(())
}
