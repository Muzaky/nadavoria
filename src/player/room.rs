//! The player in a room of "Listen with friends". As the host it plays as always, and says what it does. As a
//! friend it plays what the room plays: the user's own queue waits, and most buttons only ask the host.

use std::time::Duration;

use super::{Inner, Player, Queue, SavedState, Stage, Upcoming, worker};
use crate::{
    blend::Blend,
    engine::{Cmd, now_us},
    log,
    model::Track,
    room::{
        Micros, Place,
        say::{AT_ONCE, Song, Wish},
    },
};

/// Songs of Spotify that a friend adds at once: each has to be looked up first.
const LOOK_UPS: usize = 10;
/// Songs of friends that may wait in the queue.
const WAITING: usize = 200;

/// What the player tells its room.
pub enum Tell {
    /// `at` seconds into the queue's item `index` are heard at `when`.
    Heard {
        generation: u64,
        index: usize,
        at: f64,
        when: Micros,
    },
    /// What is left out of a song, and how one comes in after the one before.
    Cuts(String, Vec<(f64, f64)>),
    Over(String, Blend),
    Wish(Wish),
    /// This friend alone paused, or wants to be back where the others are.
    Away,
    Back,
    /// The sleep timer is over.
    Leave,
}

pub(super) struct InRoom {
    tell: Box<dyn Fn(Tell) + Send>,
    /// While another app is the host.
    guest: Option<Guest>,
}

#[derive(Default)]
pub(super) struct Guest {
    pub host: String,
    pub free: bool,
    /// Only this one paused.
    away: bool,
    /// The host did.
    paused: bool,
    aim: Option<Aim>,
    /// The song that does not play here.
    barred: String,
    songs: Vec<Song>,
}

/// Where the room is, on this device's clock, and how much further to aim since the sound takes a moment to start.
#[derive(Clone, Copy)]
pub struct Aim {
    pub place: Place,
    pub ahead: Micros,
    pub further: f64,
}

impl Aim {
    pub fn at(&self) -> f64 {
        (self.place.at(now_us() + self.ahead) + self.further).max(0.0)
    }
}

/// What the room has to know about the player, looked at often.
#[derive(Clone, Default)]
pub struct Look {
    pub index: Option<usize>,
    pub generation: u64,
    /// Another one whenever what follows may be something else.
    pub mark: (u64, u64),
    pub playing: bool,
    /// Something is heard: it is neither paused nor loading.
    pub sounding: bool,
    /// Nothing is loaded, or on its way.
    pub idle: bool,
    /// This song does not play here.
    pub barred: bool,
    pub away: bool,
    pub position: f64,
    pub duration: f64,
}

impl Inner {
    pub(super) fn guest(&self) -> Option<&Guest> {
        self.room.as_ref()?.guest.as_ref()
    }

    fn guest_mut(&mut self) -> Option<&mut Guest> {
        self.room.as_mut()?.guest.as_mut()
    }

    pub(super) fn tell(&self, what: impl FnOnce() -> Tell) {
        if let Some(r) = &self.room {
            (r.tell)(what());
        }
    }

    /// A friend whose sleep timer is over goes; a host's music only stops.
    pub(super) fn leave_room(&self) {
        if self.guest().is_some() {
            self.tell(|| Tell::Leave);
        }
    }

    pub(super) fn aim(&mut self) -> Option<Aim> {
        self.guest_mut()?.aim.take()
    }

    /// What a friend leaves out of a song: the same as the host.
    pub(super) fn cuts_of_room(&self, id: &str) -> Option<Vec<(f64, f64)>> {
        let g = self.guest()?;
        Some(g.songs.iter().find(|s| s.id == id).map(|s| s.cuts.clone()).unwrap_or_default())
    }

    pub(super) fn blend_of_room(&self, id: &str) -> Option<Blend> {
        self.guest()?.songs.iter().find(|s| s.id == id)?.over
    }

    /// A friend does not go on to another song when one does not play, but waits for the room to.
    pub(super) fn bar(&mut self) -> bool {
        let id = self.queue.current().map(|t| t.video_id.clone()).unwrap_or_default();
        let Some(g) = self.guest_mut() else { return false };
        g.barred = id;
        self.message = "This song isn't available for you. You're back with the next one.".into();
        true
    }

    fn hint(&mut self, what: &str) {
        (self.message, self.brief) = (what.into(), true);
    }
}

impl Player {
    /// Says something in passing: the window takes it away after a moment.
    pub fn hint(&self, what: &str) {
        self.lock().hint(what);
        (self.changed)();
    }

    /// What is only for the host to do. Says so, and `true`, to a friend.
    pub(super) fn host_only(&self) -> bool {
        let mut i = self.lock();
        let Some(host) = i.guest().map(|g| g.host.clone()) else { return false };
        i.hint(&format!("{host} picks the music."));
        drop(i);
        (self.changed)();
        true
    }

    /// `true` for a friend, whose app asks the host, or says that only the host can.
    pub fn wish(&self, w: Wish) -> bool {
        let i = self.lock();
        let Some(g) = i.guest() else { return false };
        if !g.free && !matches!(w, Wish::Add(_) | Wish::Take(_)) {
            drop(i);
            return self.host_only();
        }
        i.tell(|| Tell::Wish(w));
        true
    }

    /// A friend's pause and play are for itself only. `false` when this is not one.
    pub(super) fn apart(&self, play: bool) -> bool {
        let mut i = self.lock();
        let playing = i.playing;
        let Some(g) = i.guest_mut() else { return false };
        g.away = !play;
        let (host, paused) = (g.host.clone(), g.paused);
        if play {
            i.tell(|| Tell::Back);
            if paused {
                i.hint(&format!("{host} paused the music."));
            }
        } else {
            if playing {
                self.halt(&mut i);
            }
            i.tell(|| Tell::Away);
        }
        drop(i);
        (self.changed)();
        true
    }

    /// A friend adds songs for everyone.
    pub fn share(&self, tracks: Vec<Track>) {
        let mut look_ups = 0;
        let mut few = tracks;
        few.retain(|t| {
            look_ups += usize::from(t.unmatched());
            !t.unmatched() || look_ups <= LOOK_UPS
        });
        few.truncate(AT_ONCE);
        let Some(me) = self.me.upgrade().filter(|_| !few.is_empty()) else { return };
        worker("share", move || {
            let known = |t: Track| match me.finder.get().filter(|_| t.unmatched()) {
                Some(find) => find(&t).inspect_err(|e| log::line(&format!("not added: {e}"))).ok(),
                None => Some(t).filter(|t| !t.unmatched()),
            };
            let songs: Vec<Song> = few.into_iter().filter_map(known).map(|t| Song::of(&t)).collect();
            let said = match songs.len() {
                0 => "Nothing was added: YouTube Music does not have it.".into(),
                1 => "Added for everyone.".into(),
                n => format!("Added {n} songs for everyone."),
            };
            if songs.is_empty() || me.wish(Wish::Add(songs)) {
                me.hint(&said);
            }
        });
    }

    /// Opens a room: the player goes on, and tells what it does.
    pub fn open_room(&self, tell: Box<dyn Fn(Tell) + Send>) {
        self.lock().room = Some(InRoom { tell, guest: None });
        self.engine.send(Cmd::Tell(true));
    }

    /// Goes into a friend's room. The user's own queue waits as it is.
    pub fn enter_room(&self, tell: Box<dyn Fn(Tell) + Send>, host: &str, free: bool) {
        let own = self.saved();
        let mut i = self.lock();
        self.stop(&mut i);
        i.aside = Some(own);
        i.room = Some(InRoom { tell, guest: Some(Guest { host: host.into(), free, ..Guest::default() }) });
        i.queue = Queue::default();
        i.queue_version += 1;
        (i.live, i.position, i.duration, i.failures) = (false, 0.0, 0.0, 0);
        i.message = format!("Catching up with {host}…");
        i.brief = false;
        self.engine.send(Cmd::Tell(true));
        drop(i);
        (self.changed)();
    }

    /// This friend is the host from now on.
    pub fn lead_room(&self) {
        let mut i = self.lock();
        if let Some(r) = &mut i.room {
            r.guest = None;
        }
        i.upcoming = None;
        i.orders += 1;
        self.engine.send(Cmd::Next(None));
        drop(i);
        (self.changed)();
    }

    /// The room is over, for this one at least. Who had put a queue aside has it back, paused.
    pub fn leave_room(&self) {
        let mut i = self.lock();
        if i.room.take().is_none() {
            return;
        }
        self.engine.send(Cmd::Tell(false));
        i.queue.forget_friends();
        if let Some(SavedState { queue, position_s, .. }) = i.aside.take() {
            self.stop(&mut i);
            i.duration = queue.current().map_or(0.0, |t| t.duration_s as f64);
            (i.queue, i.position, i.live) = (queue, position_s, false);
            i.message.clear();
        }
        i.queue_version += 1;
        drop(i);
        (self.changed)();
    }

    pub fn look(&self) -> Look {
        let i = self.lock();
        Look {
            index: i.queue.current_index(),
            generation: i.generation,
            mark: (i.queue_version, i.orders),
            playing: i.playing,
            // shortcut: friends do not hear live radio, for its songs have no beginning to count from.
            sounding: i.playing && !i.waiting && i.stage == Stage::Loaded && !i.live,
            idle: i.stage == Stage::Idle,
            barred: i.guest().is_some_and(|g| i.queue.current().is_some_and(|t| t.video_id == g.barred)),
            away: i.guest().is_some_and(|g| g.away),
            position: i.position,
            duration: i.duration,
        }
    }

    pub fn ahead(&self, n: usize) -> Vec<Track> {
        self.lock().queue.ahead(n)
    }

    pub fn room_rules(&self, host: &str, free: bool) {
        if let Some(g) = self.lock().guest_mut() {
            (g.host, g.free) = (host.into(), free);
        }
    }

    /// The room's songs, for a friend. `true` when the one that plays here is the first or the second of them, and
    /// goes on.
    pub fn room_songs(&self, songs: Vec<Song>) -> bool {
        let mut i = self.lock();
        let playing = i.queue.current().filter(|_| i.stage != Stage::Idle).map(|t| t.video_id.clone());
        let here = songs.iter().take(2).position(|s| Some(&s.id) == playing.as_ref());
        // One without friends to keep: the host's app has seen to that.
        let mut queue = Queue::default();
        queue.set(songs.iter().map(Song::track).collect(), here.unwrap_or(0));
        i.queue = queue;
        i.queue_version += 1;
        let Some(g) = i.guest_mut() else { return false };
        g.songs = songs;
        if here.is_some() {
            self.plan(&mut i);
        } else {
            self.stop(&mut i);
            i.position = 0.0;
            i.duration = i.queue.current().map_or(0.0, |t| t.duration_s as f64);
        }
        drop(i);
        (self.changed)();
        here.is_some()
    }

    /// The host found out more about a song.
    pub fn room_about(&self, song: Song) {
        let mut i = self.lock();
        let Some(g) = i.guest_mut() else { return };
        for s in g.songs.iter_mut().filter(|s| s.id == song.id) {
            (s.cuts, s.over) = (song.cuts.clone(), song.over);
        }
        if let (Some(Upcoming { generation, id, .. }), Some(how)) = (&i.upcoming, song.over)
            && *id == song.id
        {
            // The engine takes it only once it has the song; else it is told with that.
            self.engine.send(Cmd::Blend(*generation, how));
        }
        let now = i.queue.current().filter(|t| t.video_id == song.id && i.stage == Stage::Loaded).cloned();
        if let (Some(now), Some(me)) = (now, self.me.upgrade()) {
            worker("skips", move || drop(me.file(&now)));
        }
    }

    /// A friend plays the room's song `index` from where the room is.
    pub fn go(&self, index: usize, aim: Aim) {
        let mut i = self.lock();
        let Some(g) = i.guest_mut() else { return };
        (g.aim, g.paused) = (Some(aim), false);
        if i.stage == Stage::Loaded && i.queue.current_index() == Some(index) {
            i.aim();
            (i.position, i.playing) = (aim.at(), true);
            self.engine.send(Cmd::Seek(Duration::try_from_secs_f64(i.position).unwrap_or_default()));
            self.engine.send(Cmd::Play);
        } else if i.queue.jump(index).is_some() {
            self.start(&mut i, aim.at());
        }
        drop(i);
        (self.changed)();
    }

    /// The room is paused, or loads: a friend shows where, and has the song ready.
    pub fn hold(&self, index: usize, at: f64) {
        let mut i = self.lock();
        let Some(g) = i.guest_mut() else { return };
        g.paused = true;
        if i.queue.current_index() == Some(index) && i.stage != Stage::Idle {
            if i.playing {
                self.halt(&mut i);
            }
        } else if let Some(t) = i.queue.jump(index).cloned() {
            self.stop(&mut i);
            i.duration = t.duration_s as f64;
            if let Some(me) = self.me.upgrade().filter(|_| !t.unmatched()) {
                worker("next", move || drop(me.file(&t)));
            }
        }
        i.position = at;
        // Nobody is being caught up with.
        i.message.clear();
        drop(i);
        (self.changed)();
    }

    pub fn bend(&self, by: i32) {
        self.engine.send(Cmd::Bend(by));
    }

    /// Does what the friend `by` asked for, as far as `free` lets it. What to tell the host about it, if anything.
    pub fn grant(&self, by: &str, wish: Wish, free: bool) -> Option<String> {
        match wish {
            Wish::Add(songs) => {
                let room = WAITING.saturating_sub(self.lock().queue.unheard().len());
                let tracks: Vec<Track> =
                    songs.iter().take(room).map(|s| Track { by: by.into(), ..s.track() }).collect();
                let said = match &tracks[..] {
                    [] => return None,
                    [one] => format!("{by} added “{}”.", one.title),
                    more => format!("{by} added {} songs.", more.len()),
                };
                self.act(|i| {
                    // With nothing left to play, or nothing yet, somebody waits for just this.
                    let next = i.queue.items().is_empty() || i.ended;
                    i.queue.add(tracks);
                    i.queue_version += 1;
                    if next && i.queue.advance(true).is_some() {
                        self.start(i, 0.0);
                    }
                    self.plan(i);
                });
                return Some(said);
            }
            Wish::Take(ids) => {
                self.with_queue(|q| q.take(by, &ids));
                return None;
            }
            _ if !free => return None,
            Wish::Next => self.next(),
            Wish::Previous => self.previous(),
            Wish::Seek(s) => self.seek(s),
            Wish::Jump(id) => {
                let index = self.lock().queue.find(&id)?;
                self.jump(index);
            }
        }
        None
    }
}
