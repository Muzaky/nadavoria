//! What is not music in a song's video, such as a scene before it begins, is not wanted. If YouTube Music has the song
//! without the video, that one takes its place. If not, the parts are left out that people marked for SponsorBlock,
//! https://sponsor.ajay.app, whose data is under CC BY-NC-SA 4.0.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    error::{Error, Result},
    innertube::{InnerTube, unix_now},
    log, matching,
    model::Track,
    store::{read_json, write_json},
    update::sha256,
};

const AGENT: &str = concat!("Nadavoria/", env!("CARGO_PKG_VERSION"));
/// The song waits for the answer. When none came, nobody is asked for a while.
const PATIENCE: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_secs(60);
/// YouTube refuses whoever searches too much, and then it is left alone.
const REFUSED: Duration = Duration::from_secs(30 * 60);
const MAX_ANSWER: u64 = 1 << 20;
/// Marks are asked for again after a day, a song after a month, and one that was not there after a week.
const FRESH_S: u64 = 24 * 60 * 60;
const SONG_S: u64 = 30 * FRESH_S;
const NO_SONG_S: u64 = 7 * FRESH_S;
/// So many videos are remembered.
const MOST: usize = 2000;
/// A part marked for a video of another length is of another cut of it, in seconds.
const SAME: f64 = 2.0;
/// A part this near to the start of the song begins it, and parts this near to each other are one.
pub const EDGE: f64 = 0.5;
/// So much at the end is nothing by itself.
const TAIL: f64 = 1.5;
/// A shorter part is not worth a jump, and with less music left the marks are wrong.
const PART: f64 = 1.0;
const MUSIC: f64 = 5.0;

/// A part as it was marked: from, to, and how long the video was then, in seconds.
pub type Mark = (f64, f64, f64);

/// What is known about a video, and since when.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    asked: u64,
    marks: Vec<Mark>,
    looked: u64,
    song: Option<Track>,
}

/// What to play for a video.
#[derive(Default, PartialEq, Debug)]
pub struct About {
    pub marks: Vec<Mark>,
    /// The song without its video.
    pub song: Option<Track>,
}

/// Finds songs by their name.
pub type Search = Box<dyn Fn(&str) -> Result<Vec<Track>> + Send + Sync>;

pub struct Skips {
    yt: Arc<InnerTube>,
    file: PathBuf,
    search: Search,
    known: Mutex<All>,
    /// Until when nobody is asked: YouTube for songs, and SponsorBlock.
    refused: Mutex<Option<Instant>>,
    failed: Mutex<Option<Instant>>,
}

#[derive(Default)]
struct All {
    known: BTreeMap<String, Known>,
    /// Not all of it is on the disk.
    changed: bool,
}

/// Whether it is a video: those have a frame of it as their picture, and songs a cover.
fn is_video(t: &Track) -> bool {
    t.thumb.contains("ytimg.com/vi")
}

fn rests(failed: &Mutex<Option<Instant>>) -> bool {
    failed.lock().unwrap().is_some_and(|until| Instant::now() < until)
}

impl Skips {
    pub fn open(yt: Arc<InnerTube>, file: PathBuf, search: Search) -> Skips {
        let known = Mutex::new(All { known: read_json(&file), changed: false });
        Skips { yt, search, known, file, refused: Mutex::default(), failed: Mutex::default() }
    }

    /// The song without its video, when it is known whether there is one: `None` until somebody looked.
    pub fn known_song(&self, t: &Track) -> Option<Option<Track>> {
        if !is_video(t) {
            return Some(None);
        }
        let all = self.known.lock().unwrap();
        let k = all.known.get(&t.video_id)?;
        let keeps = if k.song.is_some() { SONG_S } else { NO_SONG_S };
        (unix_now().saturating_sub(k.looked) < keeps).then(|| k.song.clone())
    }

    /// The same, and looks for it when it is not known. It is not written down before `keep`.
    pub fn song(&self, t: &Track) -> Result<Option<Track>> {
        if let Some(song) = self.known_song(t) {
            return Ok(song);
        }
        if rests(&self.refused) {
            return Err(Error::Refused("the last search failed a moment ago".into()));
        }
        let (name, who) = (matching::bare(t), &t.artist);
        let mut song = None;
        // YouTube Music leaves the song out of some answers.
        for q in [format!("{name} {who}"), format!("{who} {name}")] {
            let all = (self.search)(&q).inspect_err(|e| {
                let rest = if matches!(e, Error::Http(403 | 429)) { REFUSED } else { PAUSE };
                *self.refused.lock().unwrap() = Some(Instant::now() + rest);
            })?;
            song = matching::song_of(t, &all);
            if song.is_some() {
                break;
            }
        }
        self.note(&t.video_id, |k| (k.looked, k.song) = (unix_now(), song.clone()));
        Ok(song)
    }

    /// What to play for a track. Asks for what is not known, or old.
    pub fn about(&self, t: &Track) -> About {
        if !is_video(t) {
            return About::default();
        }
        let song = self.song(t).unwrap_or_else(|e| {
            log::line(&format!("{}: song of the video not looked for: {e}", t.video_id));
            None
        });
        let marks = if song.is_none() { self.known_marks(&t.video_id) } else { vec![] };
        self.keep();
        About { marks, song }
    }

    fn known_marks(&self, id: &str) -> Vec<Mark> {
        let old = self.known.lock().unwrap().known.get(id).cloned().unwrap_or_default();
        if unix_now().saturating_sub(old.asked) < FRESH_S || rests(&self.failed) {
            return old.marks;
        }
        match self.marks(id) {
            Ok(marks) => {
                self.note(id, |k| (k.asked, k.marks) = (unix_now(), marks.clone()));
                marks
            }
            Err(e) => {
                log::line(&format!("{id}: non-music parts not known: {e}"));
                *self.failed.lock().unwrap() = Some(Instant::now() + PAUSE);
                old.marks
            }
        }
    }

    fn note(&self, id: &str, f: impl FnOnce(&mut Known)) {
        let mut all = self.known.lock().unwrap();
        f(all.known.entry(id.into()).or_default());
        all.changed = true;
        while all.known.len() > MOST {
            let oldest = all.known.iter().min_by_key(|(_, k)| k.asked.max(k.looked)).map(|(id, _)| id.clone());
            oldest.and_then(|id| all.known.remove(&id));
        }
    }

    /// Writes down what is new.
    pub fn keep(&self) {
        let mut all = self.known.lock().unwrap();
        if std::mem::take(&mut all.changed)
            && let Err(e) = write_json(&self.file, &all.known)
        {
            log::line(&format!("non-music parts not kept: {e}"));
        }
    }

    /// The video that this song plays for.
    pub fn video_of(&self, song: &str) -> Option<String> {
        let all = self.known.lock().unwrap();
        all.known.iter().find(|(_, k)| k.song.as_ref().is_some_and(|s| s.video_id == song)).map(|(id, _)| id.clone())
    }

    /// SponsorBlock is told only how the id's hash begins, and answers for all videos whose hash begins so.
    fn marks(&self, id: &str) -> Result<Vec<Mark>> {
        let hash = sha256(id.as_bytes())?;
        let base = &self.yt.origins.sponsor;
        let url = format!("{base}/api/skipSegments/{}?category=music_offtopic&actionType=skip", &hash[..5]);
        let (status, body) = self.yt.http.get_within(PATIENCE, &url, &[("User-Agent", AGENT.into())], MAX_ANSWER)?;
        match status {
            200 => serde_json::from_slice(&body).map(|v| read(&v, id)).map_err(|_| Error::Parse("non-music parts")),
            // Nobody marked anything.
            404 => Ok(vec![]),
            code => Err(Error::Http(code)),
        }
    }
}

fn read(answer: &Value, id: &str) -> Vec<Mark> {
    let videos = answer.as_array().into_iter().flatten().filter(|v| v["videoID"] == id);
    let parts = videos.flat_map(|v| v["segments"].as_array().into_iter().flatten());
    parts
        .filter(|p| p["category"] == "music_offtopic" && p["actionType"] == "skip")
        .filter_map(|p| {
            Some((p["segment"][0].as_f64()?, p["segment"][1].as_f64()?, p["videoDuration"].as_f64().unwrap_or(0.0)))
        })
        .collect()
}

/// The parts to jump over in a song of this length, in order and apart from each other. One that begins at 0 or
/// ends with the song does so exactly.
pub fn parts(marks: &[Mark], long: f64) -> Vec<(f64, f64)> {
    let mut marks: Vec<(f64, f64)> = marks
        .iter()
        .filter(|m| long > 0.0 && (m.2 <= 0.0 || (m.2 - long).abs() <= SAME))
        .map(|m| (if m.0 <= EDGE { 0.0 } else { m.0 }, if m.1 >= long - TAIL { long } else { m.1 }))
        .filter(|m| m.1 - m.0 >= PART)
        .collect();
    marks.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut parts: Vec<(f64, f64)> = vec![];
    for m in marks {
        match parts.last_mut() {
            Some(p) if m.0 <= p.1 + EDGE => p.1 = p.1.max(m.1),
            _ => parts.push(m),
        }
    }
    if long - parts.iter().map(|p| p.1 - p.0).sum::<f64>() < MUSIC {
        parts.clear();
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        net::{Http, Origins},
        testserver::{Resp, TestServer},
    };
    use serde_json::json;

    #[test]
    fn marks_become_parts() {
        assert_eq!(parts(&[(180.0, 199.0, 200.4), (0.3, 12.0, 0.0)], 200.0), [(0.0, 12.0), (180.0, 200.0)]);
        // They overlap, or nearly meet.
        assert_eq!(parts(&[(50.0, 60.0, 0.0), (40.0, 55.0, 0.0), (60.3, 70.0, 0.0)], 200.0), [(40.0, 70.0)]);
        assert_eq!(parts(&[(0.0, 12.0, 230.0)], 200.0), [], "another cut");
        assert_eq!(parts(&[(20.0, 20.5, 0.0)], 200.0), [], "too short");
        assert_eq!(parts(&[(0.0, 199.0, 0.0)], 200.0), [], "all of it");
        assert_eq!(parts(&[(0.0, 12.0, 0.0)], 0.0), [], "a stream");
        assert_eq!(parts(&[(f64::NAN, 12.0, 0.0), (30.0, 20.0, 0.0)], 200.0), []);
    }

    fn video(id: &str) -> Track {
        Track {
            video_id: id.into(),
            title: "Song".into(),
            artist: "X".into(),
            duration_s: 200,
            thumb: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            ..Track::default()
        }
    }

    /// `lonely` are videos whose song is nowhere.
    fn open(base: &str, dir: &std::path::Path) -> Skips {
        let yt = InnerTube::new(Http::new(None).unwrap(), Origins::all(base));
        let song = Track { video_id: "sssssssssss".into(), duration_s: 150, thumb: "cover".into(), ..video("s") };
        let search = move |q: &str| {
            if q.contains("fails") {
                Err(Error::Http(if q.contains("too much") { 403 } else { 503 }))
            } else {
                Ok(vec![song.clone()])
            }
        };
        Skips::open(Arc::new(yt), dir.join("skips.json"), Box::new(search))
    }
    fn lonely(id: &str) -> Track {
        Track { title: "Only here".into(), ..video(id) }
    }

    #[test]
    fn it_asks_without_saying_which_video_and_remembers() {
        let part = |from: f64, to: f64, category: &str| json!({"category": category, "actionType": "skip", "segment": [from, to], "videoDuration": 200.0});
        let s = TestServer::start(move |_| {
            Resp::json(&json!([
                {"videoID": "bbbbbbbbbbb", "segments": [part(1.0, 9.0, "music_offtopic")]},
                {"videoID": "aaaaaaaaaaa", "segments": [part(0.0, 12.5, "music_offtopic"), part(20.0, 30.0, "sponsor")]},
            ]))
        });
        let d = tempfile::tempdir().unwrap();
        let skips = open(&s.base, d.path());
        assert_eq!(skips.about(&lonely("aaaaaaaaaaa")), About { marks: vec![(0.0, 12.5, 200.0)], song: None });
        let hash = sha256(b"aaaaaaaaaaa").unwrap();
        assert_eq!(s.count(&format!("/api/skipSegments/{}?", &hash[..5])), 1);
        assert_eq!(s.count("aaaaaaaaaaa"), 0);
        skips.about(&Track { thumb: "https://lh3.googleusercontent.com/x".into(), ..lonely("ddddddddddd") });
        assert_eq!(s.count("/api/skipSegments"), 1, "a song has none, so nobody is asked");
        // From the disk, and without a network.
        let skips = open("http://127.0.0.1:9", d.path());
        assert_eq!(skips.about(&lonely("aaaaaaaaaaa")).marks.len(), 1);
        assert_eq!(skips.about(&lonely("ccccccccccc")), About::default());
        assert_eq!(skips.known.lock().unwrap().known["ccccccccccc"].asked, 0, "it is asked for again");
    }

    #[test]
    fn a_song_takes_the_place_of_its_video() {
        let s = TestServer::start(|_| Resp::new(404, "Not Found"));
        let d = tempfile::tempdir().unwrap();
        let skips = open(&s.base, d.path());
        let id = |t: Option<Track>| t.map(|t| t.video_id);
        assert_eq!(skips.known_song(&video("aaaaaaaaaaa")), None, "nobody looked");
        assert_eq!(id(skips.about(&video("aaaaaaaaaaa")).song).unwrap(), "sssssssssss");
        assert_eq!(id(skips.known_song(&video("aaaaaaaaaaa")).unwrap()).unwrap(), "sssssssssss");
        assert_eq!(skips.video_of("sssssssssss").unwrap(), "aaaaaaaaaaa");
        assert_eq!(s.count("/api/skipSegments"), 0, "nothing has to be left out");
        assert_eq!(skips.song(&lonely("bbbbbbbbbbb")).unwrap(), None);
        assert_eq!(skips.known_song(&lonely("bbbbbbbbbbb")), Some(None));
        assert!(skips.song(&Track { title: "It fails".into(), ..video("ccccccccccc") }).is_err());
        assert!(skips.song(&video("ddddddddddd")).is_err(), "nobody is asked for a while");
        let rests = |s: &Skips| s.refused.lock().unwrap().unwrap() - Instant::now();
        assert!(rests(&skips) <= PAUSE);
        *skips.refused.lock().unwrap() = None;
        assert!(skips.song(&Track { title: "It fails, too much".into(), ..video("ccccccccccc") }).is_err());
        assert!(rests(&skips) > PAUSE, "a refusal is taken seriously");
        skips.keep();
        assert!(open(&s.base, d.path()).known_song(&lonely("bbbbbbbbbbb")).is_some(), "from the disk");
    }
}
