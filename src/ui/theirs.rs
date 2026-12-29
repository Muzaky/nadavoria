//! Spotify in the window: home of the two together, its library, signing in, and its songs.

use std::rc::Rc;

use slint::{Global, Model, SharedString};

use super::{
    Block, Items, Loaded, Place, SPOTIFYS, State, Ui, spawn,
    views::{self, Layout, RowRef},
};
use crate::{
    Page, Prefs,
    catalog::LibraryList,
    error::{Error, Result},
    log,
    model::{SPOTIFY_TRACK, Track},
    spotify::{Library, Spotify},
    store::Shows,
};

/// The home that is on its way: YouTube's and Spotify's come when they come.
#[derive(Default)]
pub struct Homes {
    ticket: u64,
    /// Answers still to come.
    waits: usize,
    /// Spotify's, when it came first: put in later it would push down what somebody reads already.
    held: Option<Vec<Block>>,
    failed: Option<Error>,
}

impl Ui {
    /// Whether YouTube and Spotify are to be shown.
    pub(super) fn shows(&self) -> (bool, bool) {
        let shows = self.app.settings.lock().unwrap().shows;
        (shows != Shows::Spotify, shows == Shows::Spotify || shows == Shows::Both && self.app.spotify.signed_in())
    }

    pub(super) fn show_only(self: &Rc<Self>, shows: Shows) {
        if self.app.settings.lock().unwrap().shows == shows {
            return;
        }
        self.change(|s| s.shows = shows);
        self.outdated();
        self.load();
    }

    /// Home and Library are of another choice or account, and are asked for again when they open.
    pub(super) fn outdated(&self) {
        let mut views = self.views.borrow_mut();
        for place in [Place::Home, Place::Library] {
            if let Some(v) = views.find(&place) {
                v.loaded_at = None;
            }
        }
    }

    pub(super) fn load_home(self: &Rc<Self>) {
        let (youtube, spotify) = self.shows();
        let ticket = self.views.borrow_mut().begin();
        let waits = usize::from(youtube) + usize::from(spotify);
        *self.homes.borrow_mut() = Homes { ticket, waits, ..Homes::default() };
        Page::get(&self.window).set_waits_for_spotify(youtube && spotify);
        self.show_page();
        if youtube {
            let app = self.app.clone();
            let ask = move || {
                let (shelves, playlists) = std::thread::scope(|s| {
                    let ask = || app.catalog.library(LibraryList::Playlists);
                    let playlists = app.account.signed_in().then(|| s.spawn(ask));
                    (app.catalog.home(), playlists.and_then(|p| p.join().ok()))
                });
                let playlists = playlists.and_then(|p| {
                    p.inspect_err(|e| app.player.say(&format!("Your playlists could not be loaded: {e}"))).ok()
                });
                Ok(views::home(shelves?, playlists))
            };
            spawn(ask, move |ui, r| ui.home_came(ticket, true, r));
        }
        if spotify {
            let app = self.app.clone();
            let ask = move || {
                let shelves = app.spotify.home()?;
                let own = app.spotify.first_playlists();
                let own = own.inspect_err(|e| log::line(&format!("no playlists of Spotify: {e}")));
                Ok(views::spotify_home(shelves, own.unwrap_or_default()))
            };
            spawn(ask, move |ui, r| ui.home_came(ticket, false, r));
        }
    }

    fn home_came(self: &Rc<Self>, ticket: u64, youtube: bool, r: Result<Vec<Block>>) {
        let mut h = self.homes.borrow_mut();
        if h.ticket != ticket {
            return;
        }
        h.waits -= 1;
        if !youtube {
            Page::get(&self.window).set_waits_for_spotify(false);
        }
        let mut blocks = match r {
            Ok(b) if !youtube && h.waits > 0 => {
                h.held = Some(b);
                return;
            }
            Ok(b) => b,
            Err(e) => {
                log::line(&format!("home of {} not loaded: {e:?}", if youtube { "YouTube" } else { "Spotify" }));
                self.show_spotify(); // Settings may be open, and a refused sign-in shows there.
                let ready = self.views.borrow_mut().holder(ticket).is_some_and(|v| v.state == State::Ready);
                if ready || h.held.is_some() {
                    let whose = if youtube { "YouTube’s" } else { "Spotify’s" };
                    self.app.player.say(&format!("{whose} part of Home is missing: {e}"));
                }
                if ready {
                    return;
                }
                if h.held.is_none() {
                    // The first to fail says why, unless the other comes.
                    let e = h.failed.take().unwrap_or(e);
                    if h.waits > 0 {
                        h.failed = Some(e);
                        return;
                    }
                    drop(h);
                    if self.views.borrow_mut().finish(ticket, Err(e)) {
                        self.show_page();
                    }
                    return;
                }
                vec![]
            }
        };
        if let Some(held) = h.held.take() {
            blocks = views::both(blocks, held);
        }
        if let Some(e) = h.failed.take() {
            self.app.player.say(&format!("YouTube’s part of Home is missing: {e}"));
        }
        drop(h);
        self.likes.borrow_mut().learn_from(blocks.iter().flat_map(|b| b.tracks()));
        let mut views = self.views.borrow_mut();
        let Some(v) = views.holder(ticket) else { return };
        let mut scroll = 0.0;
        if v.state == State::Ready {
            let (top, sizes) = (self.room.get().1, self.sizes());
            let before = Layout::new(&v.blocks, top, &sizes);
            let block = |r: &RowRef| match r {
                RowRef::Heading(b) | RowRef::Track(b, _) | RowRef::Cards(b, _) | RowRef::Strip(b) => *b,
            };
            // What somebody looks at stays where it is.
            let seen = before.rows.iter().find(|(y, r)| y + sizes.of(r) > v.scroll);
            let seen = seen.map(|(y, r)| (*y, v.blocks[block(r)].title.clone())).filter(|_| v.scroll > 0.0);
            scroll = v.scroll;
            blocks = views::both(std::mem::take(&mut v.blocks), blocks);
            if let Some((y, title)) = seen {
                let after = Layout::new(&blocks, top, &sizes);
                let now = after.rows.iter().find(|(_, r)| blocks[block(r)].title == title);
                scroll += now.map_or(0.0, |(now, _)| now - y);
            }
        }
        let shows = views.finish(ticket, Ok(Loaded { blocks, ..Loaded::default() }));
        if let Some(v) = views.holder(ticket) {
            v.scroll = scroll;
        }
        drop(views);
        if shows {
            self.show_page();
        }
    }

    /// Puts what somebody has on Spotify into the open library.
    pub(super) fn load_theirs(self: &Rc<Self>) {
        let app = self.app.clone();
        Page::get(&self.window).set_library_waits(true);
        spawn(
            move || app.spotify.library(),
            |ui, r| {
                Page::get(&ui.window).set_library_waits(false);
                ui.show_spotify();
                if !ui.app.spotify.signed_in() && r.is_ok() {
                    return;
                }
                let mut views = ui.views.borrow_mut();
                let Some(v) = views.find(&Place::Library) else { return };
                match r {
                    Ok(Library { playlists, albums, artists }) => {
                        for (title, cards) in SPOTIFYS.into_iter().zip([playlists, albums, artists]) {
                            if let Some(b) = v.blocks.iter_mut().find(|b| b.title == title) {
                                b.items = Items::Cards(cards);
                            }
                        }
                    }
                    Err(e) => {
                        v.loaded_at = None;
                        ui.app.player.say(&format!("Your Spotify library could not be loaded: {e}"));
                    }
                }
                let shows = views.now().place == Place::Library;
                drop(views);
                if shows {
                    ui.show_page();
                }
            },
        );
    }

    pub(super) fn show_spotify(&self) {
        let p = Prefs::get(&self.window);
        let (s, name) = (&self.app.spotify, self.app.spotify.name());
        p.set_spotify_in(s.signed_in());
        p.set_spotify_refused(s.refused());
        p.set_spotify_initial(name.chars().next().unwrap_or('S').to_uppercase().to_string().into());
        p.set_spotify_name(if name.is_empty() { "Signed in".into() } else { name.into() });
    }

    /// Signs in to Spotify, or out.
    pub(super) fn spotify(self: &Rc<Self>, work: impl FnOnce(&Spotify) -> Result<()> + Send + 'static) {
        let p = Prefs::get(&self.window);
        if p.get_spotify_busy() {
            return;
        }
        p.set_spotify_busy(true);
        p.set_spotify_note(SharedString::new());
        let app = self.app.clone();
        spawn(
            move || work(&app.spotify),
            |ui, r| {
                let p = Prefs::get(&ui.window);
                p.set_spotify_busy(false);
                let cancelled = matches!(r, Err(Error::Cancelled));
                if let Err(e) = &r
                    && !cancelled
                {
                    p.set_spotify_note(e.to_string().into());
                    ui.app.player.say(&e.to_string());
                }
                ui.show_spotify();
                if cancelled {
                    return;
                }
                let there = ui.app.spotify.signed_in();
                let shows = ui.app.settings.lock().unwrap().shows;
                // Who signs in wants to see it, and who signed out has nothing to see.
                if there && shows == Shows::YouTube || !there && shows == Shows::Spotify {
                    ui.change(|s| s.shows = Shows::Both);
                }
                ui.outdated();
                let here = ui.views.borrow().now().place.clone();
                if here != Place::Settings {
                    return ui.load();
                }
                if there {
                    // Brings the name, too.
                    let app = ui.app.clone();
                    spawn(move || app.spotify.library(), |ui, _| ui.show_spotify());
                }
            },
        );
    }

    /// Goes on with a song once it is known which one it is on YouTube Music.
    pub(super) fn matched(self: &Rc<Self>, t: Track, then: impl FnOnce(&Rc<Self>, Track) + Send + 'static) {
        if !t.unmatched() {
            return then(self, t);
        }
        let app = self.app.clone();
        spawn(
            move || app.matcher.find(&t).map_err(|e| format!("“{}”: {e}", t.title)),
            |ui, r| match r {
                Ok(t) => {
                    ui.learn_ids();
                    then(ui, t);
                }
                Err(e) => ui.app.player.say(&e),
            },
        );
    }

    /// Somebody heard that it is the wrong song.
    pub(super) fn another(self: &Rc<Self>, t: Track) {
        self.app.player.say(&format!("Looking for another “{}”…", t.title));
        let app = self.app.clone();
        let old = t.video_id.clone();
        spawn(
            move || (app.matcher.another(&t), t.title),
            move |ui, (r, title)| match r {
                Ok(new) => {
                    if !ui.is_guest() {
                        ui.app.player.with_queue(|q| q.replace(&old, &new));
                    }
                    ui.show_rows(true);
                    ui.tell(&format!("“{title}” is another recording now."));
                }
                Err(e) => ui.app.player.say(&format!("No other “{title}” was found: {e}")),
            },
        );
    }

    /// Tells the rows in sight which song each of Spotify's is, as far as that is known now.
    pub(super) fn learn_ids(&self) {
        for (i, mut row) in self.rows.iter().enumerate() {
            if let Some(id) = self.app.matcher.known_id(&row.id) {
                row.heart = self.likes.borrow().has(&id);
                (row.saved, row.progress) = self.saved(&id);
                row.id = id.into();
                self.rows.set_row_data(i, row);
                continue;
            }
            for (n, card) in row.cards.iter().enumerate().filter(|(_, c)| c.id.starts_with(SPOTIFY_TRACK)) {
                let now = self.loved(card.clone());
                if now != card {
                    row.cards.set_row_data(n, now);
                }
            }
        }
    }
}
