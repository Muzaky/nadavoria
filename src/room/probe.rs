//! `nadavoria --room`: a room without a window, to measure how well two players keep together.
//!
//! `--room open <pipe> <video id>[,<video id>…] [volume] [left|right] [pause@20 play@25 seek90@35 …]`
//! `--room join <pipe> <code> [volume] [left|right] [seconds]`

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        mpsc::{Receiver, channel},
    },
    time::Duration,
};

use super::{
    Clock, Do, Follow, Micros, Place, ask_again,
    link::{Heard, Link, Say},
};
use crate::{
    blend::{self, Blend},
    cache::{Cache, TrackFile},
    engine::{Cmd, Engine, Event, Sound, card, now_us},
    error::{Error, Result},
    formats::Quality,
    innertube::InnerTube,
    model::Track,
    net::{Http, Origins},
    resolver::Resolver,
    store::Paths,
};

const LOOK: Duration = Duration::from_millis(10);
/// The host tells its place again once friends would be this wrong about it.
const WRONG: f64 = 0.010;
/// Answers to wait for before the first song.
const ENOUGH: u32 = 3;

/// How often a friend tells the host how far off it is.
const TELL: Micros = 5_000_000;
/// Where songs are kept, if not where the environment says.
static CACHE: OnceLock<PathBuf> = OnceLock::new();

/// Whether `query`, typed into the search of a test build, was for a room: `room open`, or `room` and its code.
#[cfg(feature = "room-test")]
pub fn typed(query: &str, player: &Arc<crate::player::Player>, cache: &std::path::Path) -> bool {
    const PIPE: &str = "wss://rooms.fireis.my.id/";
    const SONGS: &str = "dQw4w9WgXcQ,5F28ye50-Kc,BSTsnWoslP4,9sBktY09RpU,9II3OGZETo4";
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let query = query.trim().to_lowercase();
    let Some(what) = query.strip_prefix("room ").map(str::trim) else { return false };
    // It comes with every letter.
    let open_one = what == "open";
    if !(open_one || what.len() == 6) || BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    let _ = CACHE.set(cache.to_path_buf());
    let (code, player) = (what.to_uppercase(), player.clone());
    std::thread::spawn(move || {
        let tell = |s: &str| player.say(s);
        tell("Room: connecting");
        // The notification is what lets Android go on with the screen off.
        #[cfg(target_os = "android")]
        crate::os::show(&crate::os::Playing {
            title: "Room test",
            artist: "Nadavoria",
            album: "",
            playing: true,
            buffering: false,
            live: true,
            position_ms: 0,
            duration_ms: 0,
        });
        let done = if open_one {
            open(PIPE, SONGS, 1.0, None, &[], &tell)
        } else {
            join(PIPE, &code, 1.0, None, f64::INFINITY, &tell)
        };
        tell(&done.map_or_else(|e| format!("Room: {e}"), |()| "Room: over".into()));
        #[cfg(target_os = "android")]
        crate::os::hide();
        BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
    });
    true
}

/// Songs, an engine and what it tells.
struct Deck {
    engine: Engine,
    events: Receiver<Event>,
    songs: Vec<Arc<TrackFile>>,
    /// The number of a play is the song's place in the list, and how often something was loaded.
    loads: u64,
    /// How a song comes in, where that is known.
    blends: HashMap<usize, Blend>,
}

impl Deck {
    fn new(volume: f32, side: Option<usize>) -> Deck {
        let (tx, events) = channel();
        let engine = Engine::spawn(card(side), Box::new(move |e| drop(tx.send(e))));
        engine.send(Cmd::Volume(volume));
        engine.send(Cmd::Tell(true));
        Deck { engine, events, songs: vec![], loads: 0, blends: HashMap::new() }
    }

    fn fetch(&mut self, ids: &[String]) -> Result<()> {
        let yt = Arc::new(InnerTube::new(Http::new(None)?, Origins::default()));
        let resolver = Arc::new(Resolver::new(yt, Quality::Best));
        let cache = CACHE.get().cloned().unwrap_or_else(|| Paths::from_env().cache);
        let cache = Cache::open(&cache, 2 << 30)?;
        for id in ids {
            self.songs.push(cache.track(&Track { video_id: id.clone(), ..Track::default() }, &resolver)?);
        }
        Ok(())
    }

    fn number(&self, song: usize) -> u64 {
        self.loads * 1000 + song as u64
    }

    fn play(&mut self, song: usize, at: f64) {
        let Some(track) = self.songs.get(song).cloned() else { return };
        self.loads += 1;
        let at = Duration::from_secs_f64(at.max(0.0));
        self.engine.send(Cmd::Load { generation: self.number(song), track: Sound::File(track), at, play: true });
        self.follow(song);
    }

    /// To where the room is, and `further` seconds on.
    fn go(&mut self, song: usize, place: &Place, ahead: Micros, further: f64) {
        let at = place.at(now_us() + ahead) + further;
        println!("{:8.2} jump to {at:.3} of song {song}, aiming {:.0} ms further", stamp(), further * 1e3);
        self.play(song, at);
    }

    /// Has the next song ready.
    fn follow(&self, song: usize) {
        let next = self.songs.get(song + 1).map(|t| (self.number(song + 1), t.clone()));
        self.engine.send(Cmd::Next(next));
        self.go_over(song + 1);
    }

    fn go_over(&self, song: usize) {
        if let Some(how) = self.blends.get(&song) {
            self.engine.send(Cmd::Blend(self.number(song), *how));
        }
    }

    /// The song of a number, when it is of the last load.
    fn song(&self, generation: u64) -> Option<usize> {
        (generation / 1000 == self.loads).then_some((generation % 1000) as usize)
    }
}

fn stamp() -> f64 {
    now_us() as f64 / 1e6
}

/// Something the host does at a time: `pause@20`, `play@25`, `seek90@35`.
fn plan(words: &[String]) -> Vec<(f64, String)> {
    words.iter().filter_map(|w| w.split_once('@').and_then(|(d, t)| Some((t.parse().ok()?, d.into())))).collect()
}

fn open(url: &str, ids: &str, volume: f32, side: Option<usize>, words: &[String], tell: &dyn Fn(&str)) -> Result<()> {
    let ids: Vec<String> = ids.split(',').map(String::from).collect();
    let mut deck = Deck::new(volume, side);
    deck.fetch(&ids)?;
    let mut link = Link::open(&Http::new(None)?, url)?;
    tell(&format!("code {}", link.code.as_deref().unwrap_or_default()));
    let mut plan = plan(words);
    let (blends, worked_out) = channel();
    let songs = deck.songs.clone();
    std::thread::spawn(move || {
        for (k, pair) in songs.windows(2).enumerate() {
            if let Ok(Some(how)) = blend::between(&pair[0], &pair[1], &Arc::default())
                && blends.send((k + 1, how)).is_err()
            {
                return;
            }
        }
    });
    let begun = stamp();
    deck.play(0, 0.0);
    let mut told: Option<(usize, Place)> = None;
    let mut paused = false;
    loop {
        match link.listen(LOOK)? {
            Some(Heard::Came(n)) => {
                println!("{:8.2} came {n}", stamp());
                link.say(n, &Say::Songs(ids.clone()))?;
                for (song, how) in &deck.blends {
                    link.say(n, &Say::Blend(*song, *how))?;
                }
                if let Some((song, place)) = told {
                    link.say(n, &Say::Now { song, place })?;
                }
            }
            Some(Heard::Said(n, Say::Ask(asked))) => {
                let got = now_us();
                link.say(n, &Say::Answer { asked, got, sent: now_us() })?;
            }
            Some(Heard::Said(n, Say::Off(ms))) => println!("{:8.2} friend {n} is off {ms:+.1} ms", stamp()),
            Some(Heard::Left(n)) => println!("{:8.2} left {n}", stamp()),
            _ => {}
        }
        for (song, how) in worked_out.try_iter() {
            println!("{:8.2} song {song} comes in with {how:?}", stamp());
            link.say(0, &Say::Blend(song, how))?;
            deck.blends.insert(song, how);
            deck.go_over(song);
        }
        for e in deck.events.try_iter() {
            match e {
                // What was on its way when the pause came would send the friends on again.
                Event::Heard { .. } if paused => {}
                Event::Heard { generation, at, when } => {
                    let Some(song) = deck.song(generation) else { continue };
                    let wrong = told.is_none_or(|(s, p)| s != song || !p.playing || (p.at(when) - at).abs() > WRONG);
                    if wrong {
                        let place = Place { at, time: when, playing: true };
                        told = Some((song, place));
                        link.say(0, &Say::Now { song, place })?;
                        println!("{:8.2} now song {song} at {at:.3}", stamp());
                    }
                }
                Event::Started { generation, .. } => deck.song(generation).into_iter().for_each(|s| deck.follow(s)),
                Event::Ended { .. } => return Ok(()),
                Event::Failed { why, .. } => return Err(Error::Unplayable(why)),
                _ => {}
            }
        }
        while let Some(i) = plan.iter().position(|p| stamp() - begun >= p.0) {
            let (_, what) = plan.remove(i);
            println!("{:8.2} {what}", stamp());
            let Some((song, place)) = told else { continue };
            paused = what == "pause";
            match what.as_str() {
                "pause" => {
                    let place = Place { at: place.at(now_us()), time: now_us(), playing: false };
                    deck.engine.send(Cmd::Pause);
                    told = Some((song, place));
                    link.say(0, &Say::Now { song, place })?;
                }
                "play" => deck.engine.send(Cmd::Play),
                w => {
                    if let Some(at) = w.strip_prefix("seek").and_then(|s| s.parse().ok()) {
                        deck.play(song, at);
                    }
                }
            }
        }
    }
}

fn join(url: &str, code: &str, volume: f32, side: Option<usize>, seconds: f64, tell: &dyn Fn(&str)) -> Result<()> {
    let mut link = Link::join(&Http::new(None)?, url, code)?;
    let mut deck = Deck::new(volume, side);
    let (mut clock, mut follow) = (Clock::default(), Follow::default());
    let mut now: Option<(usize, Place)> = None;
    // The song that plays here.
    let mut here = None;
    let (mut asked, mut answers, mut ask_at) = (0, 0, now_us());
    let begun = stamp();
    let mut last = vec![];
    let mut tell_at = 0;
    while stamp() - begun < seconds {
        // Fetching the songs would hold up the answers.
        if now_us() >= ask_at && !deck.songs.is_empty() {
            asked += 1;
            ask_at = now_us() + ask_again(asked);
            link.say(0, &Say::Ask(now_us()))?;
        }
        match link.listen(LOOK)? {
            Some(Heard::Said(_, Say::Answer { asked, got, sent })) => {
                let back = now_us();
                clock.answer(asked, (got, sent), back);
                answers += 1;
                let way = (back - asked - (sent - got)) as f64 / 1e3;
                let ahead = clock.ahead(back).unwrap_or(0);
                println!("{:8.2} clock ahead {ahead} us, this way {way:.1} ms", stamp());
            }
            Some(Heard::Said(_, Say::Songs(ids))) => deck.fetch(&ids)?,
            Some(Heard::Said(_, Say::Blend(song, how))) => {
                deck.blends.insert(song, how);
                deck.go_over(song);
            }
            Some(Heard::Said(_, Say::Now { song, place })) => {
                now = Some((song, place));
            }
            _ => {}
        }
        let (Some(ahead), Some((song, place))) = (clock.ahead(now_us()), now) else { continue };
        if answers < ENOUGH {
            continue;
        }
        if !place.playing {
            if here.take().is_some() {
                deck.engine.send(Cmd::Pause);
                println!("{:8.2} paused with the host", stamp());
            }
            continue;
        }
        if follow.elsewhere(here, song, now_us()) {
            deck.go(song, &place, ahead, follow.jump(now_us()));
            here = Some(song);
        }
        let events: Vec<Event> = deck.events.try_iter().collect();
        for e in events {
            match e {
                Event::Heard { generation, at, when } if deck.song(generation) == Some(song) => {
                    let off = at - place.at(when + ahead);
                    println!("{:8.2} off {:+7.1} ms", stamp(), off * 1e3);
                    last.push(off * 1e3);
                    if when >= tell_at {
                        tell_at = when + TELL;
                        link.say(0, &Say::Off(off * 1e3))?;
                        tell(&format!("In the room: {:+.0} ms", off * 1e3));
                    }
                    match follow.look(off, when) {
                        Do::Nothing => {}
                        Do::Bend(by) => {
                            println!("{:8.2} bend {by}", stamp());
                            deck.engine.send(Cmd::Bend(by));
                        }
                        Do::Jump(further) => deck.go(song, &place, ahead, further),
                    }
                }
                Event::Started { generation, .. } => {
                    if let Some(s) = deck.song(generation) {
                        here = Some(s);
                        deck.follow(s);
                    }
                }
                Event::Failed { why, .. } => return Err(Error::Unplayable(why)),
                _ => {}
            }
        }
    }
    last.sort_by(f64::total_cmp);
    if let (Some(first), Some(end)) = (last.first(), last.last()) {
        println!("off by {first:.1} to {end:.1} ms, the middle one {:.1}", last[last.len() / 2]);
    }
    Ok(())
}

pub fn run(args: &[String]) -> bool {
    let side = |s: &String| match s.as_str() {
        "left" => Some(0),
        "right" => Some(1),
        _ => None,
    };
    let volume = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let done = match (args.first().map(String::as_str), args.get(1), args.get(2)) {
        (Some("open"), Some(url), Some(ids)) => {
            open(url, ids, volume, args.get(4).and_then(side), args.get(5..).unwrap_or_default(), &|s| println!("{s}"))
        }
        (Some("join"), Some(url), Some(code)) => {
            let seconds = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(f64::INFINITY);
            join(url, code, volume, args.get(4).and_then(side), seconds, &|_| {})
        }
        _ => Err(Error::Refused("--room open <pipe> <ids>, or --room join <pipe> <code>".into())),
    };
    done.inspect_err(|e| println!("{e}")).is_ok()
}
