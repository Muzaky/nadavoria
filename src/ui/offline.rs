//! What a phone does about its network: what it may cost, downloading a whole list, and being without one.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use slint::{Global, Timer, TimerMode};

use super::{
    App, Coming, Ui, follow, later, spawn,
    views::{Place, State},
};
use crate::{
    Backend, Phone,
    error::{Error, Result},
    formats::Quality,
    model::Track,
    spotify::is_theirs,
};

/// Downloads at the same time, of a list and single ones together.
const AT_ONCE: usize = 2;
/// A network that comes and goes loads a failed page again this often at most.
const RELOAD_EVERY: Duration = Duration::from_secs(30);
/// And only once it has stayed this long.
const SETTLED: Duration = Duration::from_secs(2);

/// What songs are taken at: what somebody chose, but never the large ones where each byte may cost.
pub fn quality(set: Quality, metered: bool) -> Quality {
    if metered { Quality::DataSaver } else { set }
}

/// The page to start on: without a network, what is on this device.
pub fn open_on(online: bool) -> Place {
    if online { Place::Home } else { Place::Library }
}

/// Whether one more download may start.
pub fn may_start(running: usize, online: bool, metered: bool, wifi_only: bool) -> bool {
    running < AT_ONCE && online && !(metered && wifi_only)
}

/// How a song is told from others, the same before and after one of Spotify's is found on YouTube.
pub fn key(t: &Track) -> &str {
    if t.spotify.is_empty() { &t.video_id } else { &t.spotify }
}

/// The songs of a list that are still to be fetched, each once.
pub fn missing(tracks: Vec<Track>, here: impl Fn(&Track) -> bool) -> Vec<Track> {
    let mut seen = HashSet::new();
    tracks.into_iter().filter(|t| !here(t) && seen.insert(key(t).to_string())).collect()
}

/// All songs of a list: those that are loaded, and the rest, answer by answer.
pub fn all_tracks(
    mut tracks: Vec<Track>,
    mut more: Option<String>,
    mut fetch: impl FnMut(&str) -> Result<(Vec<Track>, Option<String>)>,
) -> Result<Vec<Track>> {
    // shortcut: a list is read to this many answers, about 20 000 songs.
    for _ in 0..200 {
        let Some(token) = more.take() else { break };
        let (next, rest) = fetch(&token)?;
        tracks.extend(next);
        more = rest;
    }
    Ok(tracks)
}

/// What to say instead of starting, when a list does not fit under the limit with the downloads there are.
/// Downloads are never thrown out for room, so it would go over it and push out all else.
pub fn too_large(tracks: &[Track], quality: Quality, limit: u64, kept: u64) -> Option<String> {
    // shortcut: sizes are told from the length, at about what YouTube's Opus takes; the true ones are known
    // only song by song.
    let a_second = if quality == Quality::Best { 20_000 } else { 8_000 };
    let seconds = |t: &Track| if t.duration_s == 0 { 240 } else { u64::from(t.duration_s) };
    let need: u64 = tracks.iter().map(|t| seconds(t) * a_second).sum();
    let size = |b: u64| match b >> 20 {
        mb @ 1024.. => format!("{:.1} GB", mb as f64 / 1024.0),
        mb => format!("{mb} MB"),
    };
    (need + kept > limit).then(|| {
        let (need, limit) = (size(need), size(limit));
        format!("This takes about {need}, more than your limit of {limit} has room for. Raise it in Settings.")
    })
}

/// The state of the network, as it was told last.
pub struct Network {
    pub online: bool,
    pub metered: bool,
    heard: bool,
    reloaded: Option<Instant>,
}

impl Default for Network {
    fn default() -> Network {
        Network { online: true, metered: false, heard: false, reloaded: None }
    }
}

#[derive(Debug, PartialEq)]
pub enum Change {
    /// The app started without a network.
    StartsWithout,
    /// It is back: a page that failed may load again.
    Back,
    Other,
}

impl Network {
    pub fn changed(&mut self, online: bool, metered: bool) -> Change {
        let change = match (online, self.heard, self.online) {
            (false, false, _) => Change::StartsWithout,
            (true, _, false) => Change::Back,
            _ => Change::Other,
        };
        (self.online, self.metered, self.heard) = (online, metered, true);
        change
    }

    /// How long to wait before a failed page loads again.
    pub fn reload_in(&self, now: Instant) -> Duration {
        let early = self.reloaded.map(|at| RELOAD_EVERY.saturating_sub(now.saturating_duration_since(at)));
        early.unwrap_or_default().max(SETTLED)
    }

    pub fn reloaded(&mut self, now: Instant) {
        self.reloaded = Some(now);
    }
}

/// What `Ui` keeps for all of this.
#[derive(Default)]
pub struct Kept {
    net: RefCell<Network>,
    queue: RefCell<Queue>,
    /// Set for a running download that is not wanted any more.
    running: RefCell<HashMap<String, Arc<AtomicBool>>>,
    reload: Timer,
}

impl Kept {
    pub fn online(&self) -> bool {
        self.net.borrow().online
    }

    pub fn metered(&self) -> bool {
        self.net.borrow().metered
    }
}

/// The phone tells how its network is, at the start and at each change.
#[cfg_attr(not(phone), allow(dead_code))]
pub(super) fn network(ui: &Rc<Ui>, online: bool, metered: bool) {
    let was = ui.offline.online();
    let change = ui.offline.net.borrow_mut().changed(online, metered);
    let phone = Phone::get(&ui.window);
    phone.set_offline(!online);
    phone.set_metered(metered);
    let set = ui.app.settings.lock().unwrap().quality;
    ui.app.resolver.set_quality(quality(set, metered));
    let (cache, matcher) = (ui.app.cache.clone(), ui.app.matcher.clone());
    let here = move |t: &Track| cache.has(&matcher.known_id(&t.video_id).unwrap_or_else(|| t.video_id.clone()));
    ui.app.player.set_offline((!online).then(|| Box::new(here) as _));
    match change {
        Change::StartsWithout if ui.views.borrow().now().place == Place::Home => ui.go(open_on(false)),
        Change::Back => {
            let wait = ui.offline.net.borrow().reload_in(Instant::now());
            ui.offline.reload.start(TimerMode::SingleShot, wait, || later(|ui| ui.reload()));
        }
        _ => {}
    }
    // Which rows are dim.
    if was != online {
        ui.show_rows(true);
    }
    ui.pump();
}

/// All songs of the list of a page, on a worker. `loaded` is what the page holds of them.
fn read_list(app: &App, of: &Place, loaded: Vec<Track>) -> Result<Vec<Track>> {
    // Asked anew: the page takes its own rest meanwhile, so it has no telling where that begins.
    let Place::Page(kind, id) = of else { return Ok(loaded) };
    let p = if is_theirs(id) { app.spotify.page(*kind, id)? } else { app.catalog.open(*kind, id)? };
    if p.tracks.is_empty() {
        return Ok(loaded);
    }
    all_tracks(p.tracks, p.more, |m| if is_theirs(m) { app.spotify.more(m) } else { app.catalog.more(m) })
}

/// Downloads one song, on a worker; one of Spotify's is looked for on YouTube Music first.
fn fetch(app: &Arc<App>, t: Track, stop: &AtomicBool) -> (Track, Result<()>) {
    static ONE_SEARCH: Mutex<()> = Mutex::new(());
    let found = if t.unmatched() {
        let _one = ONE_SEARCH.lock();
        match app.matcher.find(&t) {
            Ok(found) => {
                let song = found.clone();
                later(move |ui| ui.found(song));
                found
            }
            Err(e) => return (t, Err(e)),
        }
    } else {
        t
    };
    let r = if stop.load(Relaxed) { Err(Error::Cancelled) } else { follow(app, &found) };
    (found, r)
}

impl Ui {
    pub(super) fn connect_offline(self: &Rc<Self>) {
        let phone = Phone::get(&self.window);
        phone.set_wifi_only(self.app.settings.lock().unwrap().wifi_only);
        let me = Rc::downgrade(self);
        phone.on_set_wifi_only(move |on| {
            let Some(ui) = me.upgrade() else { return };
            ui.change(|s| s.wifi_only = on);
            Phone::get(&ui.window).set_wifi_only(on);
            ui.pump();
        });
        let me = Rc::downgrade(self);
        phone.on_download_all(move || me.upgrade().into_iter().for_each(|ui| ui.download_all()));
    }

    /// What `Phone` says about the list of the page that shows.
    pub(super) fn show_downloads(&self) {
        let views = self.views.borrow();
        let Some(view) = views.get() else { return };
        let wifi_only = self.app.settings.lock().unwrap().wifi_only;
        let (queue, net) = (self.offline.queue.borrow(), self.offline.net.borrow());
        let all = queue.downloads_all(&view.place);
        let downloads = self.downloads.borrow();
        let how_far = |t: &Track| downloads.iter().find(|d| key(&d.track) == key(t)).map_or(0.0, |d| d.progress);
        let phone = Phone::get(&self.window);
        phone.set_downloads_all(all);
        phone.set_all_progress(if all { queue.progress(how_far) } else { 0.0 });
        phone.set_all_note(if all { queue.note(net.online, net.metered, wifi_only) } else { String::new() }.into());
    }

    /// Shows a song as on its way.
    fn coming(&self, t: &Track) {
        let mut all = self.downloads.borrow_mut();
        all.retain(|d| key(&d.track) != key(t) || !d.failed);
        if !all.iter().any(|d| key(&d.track) == key(t)) {
            all.push(Coming { track: t.clone(), progress: 0.0, failed: false });
        }
    }

    /// One song, when its turn comes.
    pub(super) fn line_up(self: &Rc<Self>, t: Track) {
        if !self.offline.queue.borrow_mut().add(t.clone()) {
            return;
        }
        self.coming(&t);
        self.files_changed();
        self.pump();
    }

    /// Somebody took a song away that may wait or run.
    pub(super) fn unqueue(self: &Rc<Self>, t: &Track) {
        if !self.offline.queue.borrow().has(key(t)) {
            return;
        }
        self.offline.queue.borrow_mut().remove(key(t));
        if let Some(stop) = self.offline.running.borrow_mut().remove(key(t)) {
            stop.store(true, Relaxed);
        }
        self.downloads.borrow_mut().retain(|d| key(&d.track) != key(t));
        self.pump();
    }

    /// Starts what may start now.
    fn pump(self: &Rc<Self>) {
        loop {
            let wifi_only = self.app.settings.lock().unwrap().wifi_only;
            let (online, metered) = (self.offline.online(), self.offline.metered());
            let Some(t) = self.offline.queue.borrow_mut().take(online, metered, wifi_only) else { break };
            let stop = Arc::new(AtomicBool::new(false));
            self.offline.running.borrow_mut().insert(key(&t).into(), stop.clone());
            let (app, song, flag) = (self.app.clone(), t.clone(), stop.clone());
            spawn(move || fetch(&app, song, &flag), move |ui, (found, r)| ui.came(&found, r, &stop));
        }
        self.show_downloads();
    }

    /// A song of Spotify's that waited is known now by its video.
    fn found(self: &Rc<Self>, t: Track) {
        if let Some(d) = self.downloads.borrow_mut().iter_mut().find(|d| key(&d.track) == key(&t)) {
            d.track = t;
        }
        self.learn_ids();
    }

    /// A download from the queue has ended.
    fn came(self: &Rc<Self>, t: &Track, r: Result<()>, stop: &AtomicBool) {
        let k = key(t);
        if stop.load(Relaxed) {
            // It may have come all the same.
            if !self.offline.queue.borrow().has(k) {
                let _ = self.app.cache.remove(&t.video_id);
            }
            self.files_changed();
            return self.pump();
        }
        self.offline.running.borrow_mut().remove(k);
        let online = self.offline.online();
        let listed = self.offline.queue.borrow().in_list(k);
        let told = self.offline.queue.borrow_mut().finish(k, r.is_ok(), online);
        {
            let mut all = self.downloads.borrow_mut();
            match all.iter_mut().find(|d| key(&d.track) == k) {
                // It waits for the network.
                Some(d) if r.is_err() && !online => d.progress = 0.0,
                Some(d) if r.is_err() => d.failed = true,
                _ => all.retain(|d| key(&d.track) != k),
            }
        }
        match r {
            Err(e) if online && !listed => self.app.player.say(&format!("“{}” was not downloaded: {e}", t.title)),
            _ => {}
        }
        if let Some(note) = told {
            self.app.player.say(&note);
        }
        self.files_changed();
        self.pump();
    }

    /// The button of the page's list: starts it, or stops it.
    fn download_all(self: &Rc<Self>) {
        let (of, loaded) = {
            let views = self.views.borrow();
            let loaded: Vec<Track> = views.now().blocks.iter().flat_map(|b| b.tracks().iter().cloned()).collect();
            (views.now().place.clone(), loaded)
        };
        let press = self.offline.queue.borrow_mut().press(&of);
        match press {
            Press::Busy => self.tell("Another list is still downloading."),
            Press::Stop(running) => {
                for t in &running {
                    if let Some(stop) = self.offline.running.borrow_mut().remove(key(t)) {
                        stop.store(true, Relaxed);
                    }
                    let id = self.app.matcher.known_id(&t.video_id).unwrap_or_else(|| t.video_id.clone());
                    // One that is still being looked for has nothing to remove.
                    let _ = self.app.cache.remove(&id);
                }
                let queue = self.offline.queue.borrow();
                self.downloads.borrow_mut().retain(|d| d.failed || queue.has(key(&d.track)));
                drop(queue);
                self.files_changed();
                self.pump();
            }
            Press::Read(ticket) => {
                self.show_downloads();
                let app = self.app.clone();
                spawn(move || read_list(&app, &of, loaded), move |ui, r| ui.listed_songs(ticket, r));
            }
        }
    }

    /// The songs of the list have been read.
    fn listed_songs(self: &Rc<Self>, ticket: u64, r: Result<Vec<Track>>) {
        if !self.offline.queue.borrow().reading(ticket) {
            return;
        }
        let drop_it = |why: &str| {
            self.offline.queue.borrow_mut().drop_list(ticket);
            self.tell(why);
        };
        match r {
            Err(e) => drop_it(&format!("The list was not read: {e}")),
            Ok(all) => {
                let cache = &self.app.cache;
                let todo = missing(all, |t| self.app.matcher.known(t).is_some_and(|t| cache.is_pinned(&t.video_id)));
                let (set, limit, wifi_only) = {
                    let s = self.app.settings.lock().unwrap();
                    (s.quality, u64::from(s.cache_limit_mb) << 20, s.wifi_only)
                };
                let kept = cache.entries().iter().filter(|e| e.pinned).map(|e| e.size).sum();
                let at = quality(set, self.offline.metered() && !wifi_only);
                if let Some(why) = too_large(&todo, at, limit, kept) {
                    drop_it(&why);
                } else if todo.is_empty() {
                    drop_it("All songs here are downloaded.");
                } else {
                    todo.iter().for_each(|t| self.coming(t));
                    self.offline.queue.borrow_mut().fill(ticket, todo);
                    self.files_changed();
                }
            }
        }
        self.pump();
    }

    /// Loads again what could not be had without a network.
    fn reload(self: &Rc<Self>) {
        if !self.offline.online() {
            return;
        }
        let wants = {
            let views = self.views.borrow();
            let v = views.now();
            v.place == Place::Library || matches!(v.state, State::Failed { retry: true, .. })
        };
        self.images.borrow_mut().again();
        let b = Backend::get(&self.window);
        b.set_version(b.get_version().wrapping_add(1));
        if wants {
            self.offline.net.borrow_mut().reloaded(Instant::now());
            self.load();
        }
    }
}

/// The list that is being fetched.
struct List {
    of: Place,
    ticket: u64,
    /// Its songs; none while they are still being read.
    keys: HashSet<String>,
    total: usize,
    done: usize,
    failed: usize,
}

#[derive(Debug, PartialEq)]
pub enum Press {
    /// Read all songs of the page, then hand them to `fill` with this.
    Read(u64),
    /// Stopped: these are on their way and are to be given up.
    Stop(Vec<Track>),
    /// Another list is on its way.
    Busy,
}

/// The downloads that wait and that run. It lives as long as the app, whatever page shows.
#[derive(Default)]
pub struct Queue {
    waiting: VecDeque<Track>,
    running: Vec<Track>,
    /// Those that somebody asked for by themselves: stopping a list leaves them.
    single: HashSet<String>,
    list: Option<List>,
    tickets: u64,
}

impl Queue {
    pub fn has(&self, key_of: &str) -> bool {
        self.waiting.iter().chain(&self.running).any(|t| key(t) == key_of)
    }

    /// One song. `false` when it waits or runs already.
    pub fn add(&mut self, t: Track) -> bool {
        self.single.insert(key(&t).to_string());
        let new = !self.has(key(&t));
        if new {
            self.waiting.push_back(t);
        }
        new
    }

    /// The button of a page's list.
    pub fn press(&mut self, of: &Place) -> Press {
        match &self.list {
            Some(l) if l.of == *of => {
                let Some(l) = self.list.take() else { return Press::Busy };
                let lists = |t: &Track| l.keys.contains(key(t)) && !self.single.contains(key(t));
                self.waiting.retain(|t| !lists(t));
                let (stop, go_on) = self.running.drain(..).partition(lists);
                self.running = go_on;
                Press::Stop(stop)
            }
            Some(_) => Press::Busy,
            None => {
                self.tickets += 1;
                let (of, ticket) = (of.clone(), self.tickets);
                self.list = Some(List { of, ticket, keys: HashSet::new(), total: 0, done: 0, failed: 0 });
                Press::Read(ticket)
            }
        }
    }

    /// The songs that are still to be fetched; nothing happens when that list was stopped meanwhile.
    pub fn fill(&mut self, ticket: u64, tracks: Vec<Track>) {
        if self.list.as_ref().is_none_or(|l| l.ticket != ticket) {
            return;
        }
        let keys: HashSet<String> = tracks.iter().map(|t| key(t).to_string()).collect();
        for t in tracks {
            if !self.has(key(&t)) {
                self.waiting.push_back(t);
            }
        }
        match &mut self.list {
            Some(l) if !keys.is_empty() => (l.total, l.keys) = (keys.len(), keys),
            _ => self.list = None,
        }
    }

    /// Gives up a list that could not be read or does not fit.
    pub fn drop_list(&mut self, ticket: u64) {
        if self.list.as_ref().is_some_and(|l| l.ticket == ticket) {
            self.list = None;
        }
    }

    /// The next to start, which runs from now on.
    pub fn take(&mut self, online: bool, metered: bool, wifi_only: bool) -> Option<Track> {
        if !may_start(self.running.len(), online, metered, wifi_only) {
            return None;
        }
        let t = self.waiting.pop_front()?;
        self.running.push(t.clone());
        Some(t)
    }

    /// One that ran has ended. What failed without a network waits for one. Gives a word when that ends
    /// the list and not all of it came.
    pub fn finish(&mut self, key_of: &str, ok: bool, online: bool) -> Option<String> {
        let at = self.running.iter().position(|t| key(t) == key_of)?;
        let t = self.running.remove(at);
        if !ok && !online {
            self.waiting.push_front(t);
            return None;
        }
        self.single.remove(key_of);
        let l = self.list.as_mut().filter(|l| l.keys.contains(key_of))?;
        *(if ok { &mut l.done } else { &mut l.failed }) += 1;
        self.ended()
    }

    /// Somebody does not want this one any more.
    pub fn remove(&mut self, key_of: &str) {
        self.waiting.retain(|t| key(t) != key_of);
        self.running.retain(|t| key(t) != key_of);
        self.single.remove(key_of);
        if let Some(l) = &mut self.list
            && l.keys.remove(key_of)
        {
            l.total -= 1;
            self.ended();
        }
    }

    /// Whether a song is one of the list's.
    pub fn in_list(&self, key_of: &str) -> bool {
        self.list.as_ref().is_some_and(|l| l.keys.contains(key_of))
    }

    /// Whether the list of this ticket still waits for its songs.
    pub fn reading(&self, ticket: u64) -> bool {
        self.list.as_ref().is_some_and(|l| l.ticket == ticket && l.total == 0)
    }

    pub fn downloads_all(&self, of: &Place) -> bool {
        self.list.as_ref().is_some_and(|l| l.of == *of)
    }

    /// How far the list is, 0 to 1, with how far each running song of it is.
    pub fn progress(&self, running: impl Fn(&Track) -> f32) -> f32 {
        let Some(l) = self.list.as_ref().filter(|l| l.total > 0) else { return 0.0 };
        let on_the_way: f32 = self.running.iter().filter(|t| l.keys.contains(key(t))).map(running).sum();
        ((l.done + l.failed) as f32 + on_the_way) / l.total as f32
    }

    /// How it goes, such as "12 of 40", or why nothing does.
    pub fn note(&self, online: bool, metered: bool, wifi_only: bool) -> String {
        match &self.list {
            None => String::new(),
            Some(l) if l.total == 0 => "Reading the list…".into(),
            Some(_) if !online => "Waits for a network".into(),
            Some(_) if metered && wifi_only => "Waits for Wi-Fi".into(),
            Some(l) => format!("{} of {}", l.done, l.total),
        }
    }

    /// Ends the list once each of its songs came or did not.
    fn ended(&mut self) -> Option<String> {
        let l = self.list.as_ref().filter(|l| l.done + l.failed >= l.total)?;
        let (failed, total) = (l.failed, l.total);
        self.list = None;
        (failed > 0).then(|| format!("{failed} of {total} songs were not downloaded."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::Error, model::CardKind};

    fn t(id: &str) -> Track {
        Track { video_id: id.into(), duration_s: 200, ..Track::default() }
    }

    fn ids(t: &[Track]) -> Vec<&str> {
        t.iter().map(|t| &*t.video_id).collect()
    }

    fn page(id: &str) -> Place {
        Place::Page(CardKind::Playlist, id.into())
    }

    fn start(q: &mut Queue, of: &str, songs: &[&str]) {
        let Press::Read(ticket) = q.press(&page(of)) else { panic!("not read") };
        q.fill(ticket, songs.iter().map(|s| t(s)).collect());
    }

    /// Takes what may run now.
    fn take(q: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| q.take(true, false, true)).map(|t| t.video_id).collect()
    }

    #[test]
    fn a_metered_network_saves_data_whatever_the_switch_says() {
        use Quality::{Best, DataSaver};
        assert_eq!([quality(Best, false), quality(Best, true)], [Best, DataSaver]);
        assert_eq!([quality(DataSaver, false), quality(DataSaver, true)], [DataSaver, DataSaver]);
    }

    #[test]
    fn without_a_network_it_opens_on_the_library() {
        assert_eq!((open_on(true), open_on(false)), (Place::Home, Place::Library));
    }

    #[test]
    fn a_download_starts_when_there_is_room_and_the_network_will_do() {
        assert!(may_start(0, true, false, true) && may_start(1, true, false, true));
        assert!(!may_start(2, true, false, false), "two at a time");
        assert!(!may_start(0, false, false, false));
        assert!(!may_start(0, true, true, true), "waits for Wi-Fi");
        assert!(may_start(0, true, true, false));
    }

    #[test]
    fn what_is_here_or_twice_in_a_list_is_not_fetched() {
        let all = vec![t("a"), t("b"), t("a"), t("c")];
        assert_eq!(ids(&missing(all, |t| t.video_id == "b")), ["a", "c"]);
        let theirs = Track { video_id: "v".into(), spotify: "spotify:track:1".into(), ..Track::default() };
        assert_eq!(key(&theirs), "spotify:track:1");
        assert_eq!(key(&t("a")), "a");
    }

    #[test]
    fn a_long_list_is_read_to_its_end() {
        let all = all_tracks(vec![t("a")], Some("1".into()), |token| {
            Ok(match token {
                "1" => (vec![t("b")], Some("2".into())),
                _ => (vec![t("c")], None),
            })
        });
        assert_eq!(ids(&all.unwrap()), ["a", "b", "c"]);
        let lost = all_tracks(vec![t("a")], Some("1".into()), |_| Err(Error::Net("gone".into())));
        assert!(lost.is_err(), "half a list is not all of it");
        // An answer that names itself again is not asked for ever.
        assert!(all_tracks(vec![], Some("1".into()), |_| Ok((vec![], Some("1".into())))).is_ok());
    }

    #[test]
    fn a_list_over_the_limit_says_so() {
        let songs: Vec<Track> = (0..300).map(|_| t("a")).collect();
        // 300 songs of 200 s at 20 000 bytes a second are 1.2 GB, or 480 MB when saving.
        assert_eq!(too_large(&songs, Quality::Best, 2 << 30, 0), None);
        let said = too_large(&songs, Quality::Best, 1 << 30, 0).unwrap();
        assert!(said.contains("1.1 GB") && said.contains("1.0 GB"), "{said}");
        assert_eq!(too_large(&songs, Quality::DataSaver, 1 << 30, 0), None);
        assert!(too_large(&songs, Quality::DataSaver, 1 << 30, 900 << 20).is_some(), "downloads stay");
        let unknown = Track::default();
        assert!(too_large(&[unknown], Quality::Best, 1 << 20, 0).is_some(), "no length is not no size");
    }

    #[test]
    fn a_flapping_network_loads_a_page_again_once_in_a_while() {
        let mut n = Network::default();
        assert_eq!(n.changed(false, false), Change::StartsWithout);
        assert_eq!(n.changed(true, true), Change::Back);
        assert!(n.online && n.metered);
        assert_eq!(n.changed(true, false), Change::Other);
        assert_eq!(n.changed(false, false), Change::Other);
        let now = Instant::now();
        assert_eq!(n.reload_in(now), SETTLED);
        n.reloaded(now);
        assert_eq!(n.reload_in(now + Duration::from_secs(6)), Duration::from_secs(24));
        assert_eq!(n.reload_in(now + Duration::from_secs(60)), SETTLED);
        let mut n = Network::default();
        assert_eq!(n.changed(true, false), Change::Other);
        n.changed(false, false);
        assert_eq!(n.changed(true, false), Change::Back);
    }

    #[test]
    fn two_run_at_a_time_and_none_twice() {
        let mut q = Queue::default();
        assert!(q.add(t("x")));
        assert!(!q.add(t("x")));
        start(&mut q, "p", &["x", "a", "b"]);
        assert_eq!(take(&mut q), ["x", "a"]);
        assert!(!q.add(t("a")) && q.has("a") && q.has("b"));
        assert_eq!(q.note(true, false, true), "0 of 3");
        q.finish("x", true, true);
        assert_eq!(take(&mut q), ["b"]);
        assert_eq!(q.note(true, false, true), "1 of 3");
        assert_eq!(q.progress(|_| 0.5), (1.0 + 0.5 + 0.5) / 3.0);
    }

    #[test]
    fn a_failure_goes_on_with_the_next_and_is_counted() {
        let mut q = Queue::default();
        start(&mut q, "p", &["a", "b", "c"]);
        take(&mut q);
        assert_eq!(q.finish("a", false, true), None);
        assert_eq!(take(&mut q), ["c"]);
        assert_eq!(q.finish("b", true, true), None);
        assert_eq!(q.finish("c", false, true).unwrap(), "2 of 3 songs were not downloaded.");
        assert!(!q.downloads_all(&page("p")) && !q.has("a"));
    }

    #[test]
    fn what_fails_without_a_network_waits_for_one() {
        let mut q = Queue::default();
        start(&mut q, "p", &["a"]);
        take(&mut q);
        assert_eq!(q.finish("a", false, false), None);
        assert!(q.downloads_all(&page("p")));
        assert_eq!(q.note(false, false, true), "Waits for a network");
        assert_eq!(q.note(true, true, true), "Waits for Wi-Fi");
        assert_eq!(q.take(true, true, true), None);
        assert_eq!(take(&mut q), ["a"]);
    }

    #[test]
    fn a_list_is_stopped_by_pressing_again_and_is_the_only_one() {
        let mut q = Queue::default();
        assert!(q.add(t("x")));
        start(&mut q, "p", &["a", "b", "c"]);
        take(&mut q);
        assert!(q.downloads_all(&page("p")) && !q.downloads_all(&page("other")));
        assert_eq!(q.press(&page("other")), Press::Busy);
        let Press::Stop(running) = q.press(&page("p")) else { panic!() };
        assert_eq!(ids(&running), ["a"], "not the single one");
        assert!(q.has("x") && !q.has("b") && !q.downloads_all(&page("p")));
        start(&mut q, "p", &["x", "d", "e"]);
        assert!(!q.add(t("e")), "it waits already");
        q.press(&page("p"));
        assert!(q.has("x") && q.has("e") && !q.has("d"), "what was asked for by itself stays");
    }

    #[test]
    fn a_list_that_was_stopped_while_it_was_read_does_not_start() {
        let mut q = Queue::default();
        let Press::Read(ticket) = q.press(&page("p")) else { panic!() };
        assert!(q.downloads_all(&page("p")));
        assert_eq!(q.note(true, false, true), "Reading the list…");
        assert_eq!(q.press(&page("p")), Press::Stop(vec![]));
        q.fill(ticket, vec![t("a")]);
        assert_eq!(q.take(true, false, true), None);
        start(&mut q, "p", &[]);
        assert!(!q.downloads_all(&page("p")), "all are here");
    }

    #[test]
    fn a_song_taken_away_is_not_waited_for() {
        let mut q = Queue::default();
        start(&mut q, "p", &["a", "b"]);
        take(&mut q);
        q.remove("a");
        assert_eq!(q.note(true, false, true), "0 of 1");
        q.remove("b");
        assert!(!q.downloads_all(&page("p")));
        assert_eq!(q.finish("a", false, true), None, "it was given up, not failed");
    }
}
