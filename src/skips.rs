//! What of a song's video is not music, such as a scene before it begins. People mark such parts for SponsorBlock,
//! https://sponsor.ajay.app, whose data is under CC BY-NC-SA 4.0. For a video that nobody marked, the song itself
//! is looked for. What came of it is kept for a day.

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
const MAX_ANSWER: u64 = 1 << 20;
/// An answer is asked for again after a day, and so many songs are remembered.
const FRESH_S: u64 = 24 * 60 * 60;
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

/// What is known about a video.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct About {
    asked: u64,
    pub marks: Vec<Mark>,
    /// The song without its video, when nobody marked that and it has more than the song.
    pub song: Option<Track>,
}

/// Finds songs by their name.
pub type Search = Box<dyn Fn(&str) -> Result<Vec<Track>> + Send + Sync>;

pub struct Skips {
    yt: Arc<InnerTube>,
    file: PathBuf,
    search: Search,
    known: Mutex<BTreeMap<String, About>>,
    failed: Mutex<Option<Instant>>,
}

/// Whether it is a video: those have a frame of it as their picture, and songs a cover.
fn is_video(t: &Track) -> bool {
    t.thumb.contains("ytimg.com/vi")
}

impl Skips {
    pub fn open(yt: Arc<InnerTube>, file: PathBuf, search: Search) -> Skips {
        Skips { yt, search, known: Mutex::new(read_json(&file)), file, failed: Mutex::default() }
    }

    /// What is known about a track. Asks for it when nothing is, or that is old.
    pub fn about(&self, t: &Track) -> About {
        if !is_video(t) {
            return About::default();
        }
        let old = self.known.lock().unwrap().get(&t.video_id).cloned();
        let fresh = old.as_ref().is_some_and(|a| unix_now().saturating_sub(a.asked) < FRESH_S);
        if fresh || self.failed.lock().unwrap().is_some_and(|at| at.elapsed() < PAUSE) {
            return old.unwrap_or_default();
        }
        match self.ask(t) {
            Ok(about) => {
                let mut known = self.known.lock().unwrap();
                known.insert(t.video_id.clone(), about.clone());
                while known.len() > MOST {
                    let oldest = known.iter().min_by_key(|(_, a)| a.asked).map(|(id, _)| id.clone());
                    oldest.and_then(|id| known.remove(&id));
                }
                if let Err(e) = write_json(&self.file, &*known) {
                    log::line(&format!("non-music parts not kept: {e}"));
                }
                about
            }
            Err(e) => {
                log::line(&format!("{}: non-music parts not known: {e}", t.video_id));
                *self.failed.lock().unwrap() = Some(Instant::now());
                old.unwrap_or_default()
            }
        }
    }

    /// The video that this song plays for.
    pub fn video_of(&self, song: &str) -> Option<String> {
        let known = self.known.lock().unwrap();
        known.iter().find(|(_, a)| a.song.as_ref().is_some_and(|s| s.video_id == song)).map(|(id, _)| id.clone())
    }

    fn ask(&self, t: &Track) -> Result<About> {
        let marks = self.marks(&t.video_id)?;
        let song = if marks.is_empty() {
            let name = t.title.split(" - ").next().unwrap_or_default();
            matching::song_of(t, &(self.search)(&format!("{name} {}", t.artist))?)
        } else {
            None
        };
        Ok(About { asked: unix_now(), marks, song })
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

    fn open(base: &str, dir: &std::path::Path) -> Skips {
        let yt = InnerTube::new(Http::new(None).unwrap(), Origins::all(base));
        let song = Track { video_id: "sssssssssss".into(), duration_s: 150, thumb: "cover".into(), ..video("s") };
        Skips::open(Arc::new(yt), dir.join("skips.json"), Box::new(move |_| Ok(vec![song.clone()])))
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
        let about = skips.about(&video("aaaaaaaaaaa"));
        assert_eq!((about.marks, about.song), (vec![(0.0, 12.5, 200.0)], None));
        let hash = sha256(b"aaaaaaaaaaa").unwrap();
        assert_eq!(s.count(&format!("/api/skipSegments/{}?", &hash[..5])), 1);
        assert_eq!(s.count("aaaaaaaaaaa"), 0);
        skips.about(&Track { thumb: "https://lh3.googleusercontent.com/x".into(), ..video("ddddddddddd") });
        assert_eq!(s.count("/api/skipSegments"), 1, "a song has none, so nobody is asked");
        // From the disk, and without a network.
        let skips = open("http://127.0.0.1:9", d.path());
        assert_eq!(skips.about(&video("aaaaaaaaaaa")).marks.len(), 1);
        assert_eq!(skips.about(&video("ccccccccccc")), About::default());
        assert!(!skips.known.lock().unwrap().contains_key("ccccccccccc"), "it is asked for again");
    }

    #[test]
    fn for_a_video_that_nobody_marked_there_is_the_song() {
        let s = TestServer::start(|_| Resp::new(404, "Not Found"));
        let d = tempfile::tempdir().unwrap();
        let skips = open(&s.base, d.path());
        assert_eq!(skips.about(&video("aaaaaaaaaaa")).song.unwrap().video_id, "sssssssssss");
        assert_eq!(skips.video_of("sssssssssss").unwrap(), "aaaaaaaaaaa");
        assert_eq!(skips.about(&Track { duration_s: 151, ..video("bbbbbbbbbbb") }).song, None);
        skips.about(&video("aaaaaaaaaaa"));
        assert_eq!(s.count("/api/skipSegments"), 2);
    }
}
