//! Spotify's answers as this app's pages, cards and songs.

use serde_json::Value;

use super::{LIKED, Library};
use crate::{
    error::{Error, Result},
    model::{Card, CardKind, Item, Page, SPOTIFY_TRACK, Shelf, Track},
};

fn at<'a>(v: &'a Value, path: &str) -> &'a Value {
    v.pointer(path).unwrap_or(&Value::Null)
}

fn list<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    at(v, path).as_array().map_or(&[], |a| a)
}

fn text<'a>(v: &'a Value, path: &str) -> &'a str {
    at(v, path).as_str().unwrap_or("")
}

/// The smallest picture that is not blurry in a card; those of playlists do not tell how large they are.
fn picture(sources: &[Value]) -> String {
    let width = |s: &Value| s["width"].as_u64().unwrap_or(0);
    let good = sources.iter().filter(|s| width(s) >= 226).min_by_key(|s| width(s));
    let url = good.or(sources.iter().max_by_key(|s| width(s))).map_or("", |s| text(s, "/url"));
    if url.starts_with("https://") { url.into() } else { String::new() }
}

fn cover(v: &Value) -> String {
    picture(list(v, "/coverArt/sources"))
}

fn artists(v: &Value) -> String {
    let names: Vec<&str> = list(v, "/artists/items").iter().map(|a| text(a, "/profile/name")).collect();
    names.join(", ")
}

/// Descriptions come with links and written-out signs.
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    let signs = [("&#x27;", "'"), ("&#x2F;", "/"), ("&#39;", "'"), ("&quot;", "\""), ("&lt;", "<"), ("&gt;", ">")];
    signs.iter().fold(out, |s, (from, to)| s.replace(from, to)).replace("&amp;", "&").trim().into()
}

/// A song; `None` for an episode, a file of the user's own, or one that is gone.
fn track(v: &Value) -> Option<Track> {
    track_of(text(v, "/uri"), v)
}

fn track_of(uri: &str, v: &Value) -> Option<Track> {
    let title = text(v, "/name");
    if !uri.starts_with(SPOTIFY_TRACK) || title.is_empty() {
        return None;
    }
    let ms = ["/trackDuration/totalMilliseconds", "/duration/totalMilliseconds"].iter().find_map(|p| at(v, p).as_u64());
    let id = |v: &Value| Some(v.as_str()?.to_string());
    let album = &v["albumOfTrack"];
    Some(Track {
        video_id: uri.into(),
        spotify: uri.into(),
        title: title.into(),
        artist: artists(v),
        artist_id: id(at(v, "/artists/items/0/uri")),
        album: text(album, "/name").into(),
        album_id: id(&album["uri"]),
        duration_s: (ms.unwrap_or(0) as f64 / 1000.0).round() as u32,
        thumb: cover(album),
        explicit: text(v, "/contentRating/label") == "EXPLICIT",
        ..Track::default()
    })
}

fn card(v: &Value) -> Option<Card> {
    let id = text(v, "/uri");
    let kind = match id.split(':').nth(1)? {
        "album" => CardKind::Album,
        "artist" => CardKind::Artist,
        "playlist" => CardKind::Playlist,
        _ if id == LIKED => CardKind::Playlist,
        _ => return None,
    };
    let (title, subtitle, thumb) = match kind {
        CardKind::Artist => {
            let picture = picture(list(v, "/visuals/avatarImage/sources"));
            (text(v, "/profile/name"), "Artist".into(), picture)
        }
        CardKind::Album => {
            // An artist's own page tells the year instead.
            let year = at(v, "/date/year").as_u64().map(|y| y.to_string()).unwrap_or_default();
            let by = artists(v);
            (text(v, "/name"), if by.is_empty() { year } else { by }, cover(v))
        }
        _ => {
            let about = plain(text(v, "/description"));
            let about = if about.is_empty() { text(v, "/ownerV2/data/name").into() } else { about };
            (text(v, "/name"), about, picture(list(v, "/images/items/0/sources")))
        }
    };
    (!title.is_empty()).then(|| Card { kind, id: id.into(), title: title.into(), subtitle, thumb })
}

fn item(v: &Value) -> Option<Item> {
    track(v).map(Item::Track).or_else(|| card(v).map(Item::Card))
}

/// The shelves of home; podcasts and empty ones are left out.
pub fn home(v: &Value) -> Vec<Shelf> {
    let shelf = |s: &Value| {
        let kind = text(s, "/data/__typename");
        let title = match text(s, "/data/title/transformedLabel") {
            // What somebody plays most, without a title of its own.
            "" if kind == "HomeShortsSectionData" => "Your shortcuts",
            "" if kind == "HomeRecentlyPlayedSectionData" => "Recently played",
            "" => return None,
            t => t,
        };
        let items: Vec<Item> =
            list(s, "/sectionItems/items").iter().filter_map(|i| item(at(i, "/content/data"))).collect();
        (!items.is_empty()).then(|| Shelf { title: title.into(), items, covers: true, ..Shelf::default() })
    };
    list(v, "/home/sectionContainer/sections/items").iter().filter_map(shelf).collect()
}

/// Adds a piece of the library to `all`. How many entries it had, and how many there are.
pub fn library(v: &Value, all: &mut Library) -> (u32, u32) {
    let items = list(v, "/me/libraryV3/items");
    for c in items.iter().filter_map(|i| card(at(i, "/item/data"))) {
        let to = match c.kind {
            CardKind::Album => &mut all.albums,
            CardKind::Artist => &mut all.artists,
            _ => &mut all.playlists,
        };
        // Liked songs come first, as they do on YouTube Music.
        if c.id == LIKED { to.insert(0, c) } else { to.push(c) }
    }
    (items.len() as u32, at(v, "/me/libraryV3/totalCount").as_u64().unwrap_or(0) as u32)
}

/// The page `id`, from its song number `from` on.
pub fn page(kind: CardKind, id: &str, from: u32, v: &Value) -> Result<Page> {
    let gone = || Error::Unplayable("Spotify does not have this any more, or it is private.".into());
    if id == LIKED {
        let l = at(v, "/me/library/tracks");
        let (tracks, more) = songs(l, "/track/data", id, from);
        return Ok(Page { title: "Liked songs".into(), subtitle: count(l), tracks, more, ..Page::default() });
    }
    match kind {
        CardKind::Playlist => {
            let p = at(v, "/playlistV2");
            if text(p, "/__typename") != "Playlist" {
                return Err(gone());
            }
            let content = &p["content"];
            let (tracks, more) = songs(content, "/itemV2/data", id, from);
            let by = [text(p, "/ownerV2/data/name"), &count(content)].map(String::from);
            let subtitle = by.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            let thumb = picture(list(p, "/images/items/0/sources"));
            Ok(Page { title: text(p, "/name").into(), subtitle, thumb, tracks, more, ..Page::default() })
        }
        CardKind::Album => {
            let a = at(v, "/albumUnion");
            if text(a, "/name").is_empty() && list(a, "/tracksV2/items").is_empty() {
                return Err(gone());
            }
            let (mut tracks, more) = songs(&a["tracksV2"], "/track", id, from);
            let (title, thumb) = (text(a, "/name").to_string(), cover(a));
            for t in &mut tracks {
                (t.album, t.thumb) = (title.clone(), thumb.clone());
            }
            let year = text(a, "/date/isoString").get(..4).unwrap_or("").to_string();
            let about = [artists(a), year].into_iter().filter(|s| !s.is_empty());
            let subtitle = about.collect::<Vec<_>>().join(" · ");
            Ok(Page { title, subtitle, thumb, tracks, more, ..Page::default() })
        }
        CardKind::Artist => {
            let a = at(v, "/artistUnion");
            if text(a, "/profile/name").is_empty() {
                return Err(gone());
            }
            let top = list(a, "/discography/topTracks/items").iter().filter_map(|i| track(&i["track"]));
            let cards = |title: &str, path: &str, one: &str| {
                let items = list(a, path).iter().filter_map(|i| card(at(i, one))).map(Item::Card).collect();
                Shelf { title: title.into(), items, covers: true, ..Shelf::default() }
            };
            let shelves = [
                cards("Albums", "/discography/albums/items", "/releases/items/0"),
                cards("Singles and EPs", "/discography/singles/items", "/releases/items/0"),
                cards("Similar artists", "/relatedContent/relatedArtists/items", ""),
            ];
            Ok(Page {
                title: text(a, "/profile/name").into(),
                subtitle: "Artist".into(),
                thumb: picture(list(a, "/visuals/avatarImage/sources")),
                tracks: top.collect(),
                shelves: shelves.into_iter().filter(|s| !s.items.is_empty()).collect(),
                ..Page::default()
            })
        }
        CardKind::Podcast => Err(gone()),
    }
}

fn count(v: &Value) -> String {
    match v["totalCount"].as_u64() {
        None => String::new(),
        Some(1) => "1 song".into(),
        Some(n) => format!("{n} songs"),
    }
}

/// The songs of a piece of a list, and what asks for the next one.
fn songs(v: &Value, one: &str, id: &str, from: u32) -> (Vec<Track>, Option<String>) {
    let all = list(v, "/items");
    // Liked songs have their id beside the song instead of in it.
    let song = |i| track(at(i, one)).or_else(|| track_of(text(i, "/track/_uri"), at(i, one)));
    let tracks = all.iter().filter_map(song).collect();
    let end = u64::from(from) + all.len() as u64;
    let more = !all.is_empty() && end < v["totalCount"].as_u64().unwrap_or(0);
    (tracks, more.then(|| format!("{id}#{end}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn song(n: u32) -> Value {
        json!({
            "__typename": "Track", "uri": format!("spotify:track:t{n}"), "name": format!("Song {n}"),
            "trackDuration": {"totalMilliseconds": 200_600}, "contentRating": {"label": "EXPLICIT"},
            "artists": {"items": [
                {"uri": "spotify:artist:a", "profile": {"name": "Ann"}}, {"uri": "spotify:artist:b", "profile": {"name": "Bo"}},
            ]},
            "albumOfTrack": {"uri": "spotify:album:x", "name": "Album", "coverArt": {"sources": pictures()}},
        })
    }

    fn pictures() -> Value {
        json!([64, 640, 300].map(|w| json!({"width": w, "url": format!("https://img.test/{w}")})))
    }

    fn section(kind: &str, title: Value, items: Value) -> Value {
        let items: Vec<Value> = items.as_array().unwrap().iter().map(|i| json!({"content": {"data": i}})).collect();
        json!({"data": {"__typename": kind, "title": title}, "sectionItems": {"items": items}})
    }

    #[test]
    fn a_song_has_what_the_queue_and_the_search_need() {
        let t = track(&song(1)).unwrap();
        assert!(t.unmatched());
        assert_eq!((&*t.title, &*t.artist, t.duration_s, t.explicit), ("Song 1", "Ann, Bo", 201, true));
        assert_eq!(
            (t.artist_id.as_deref(), t.album_id.as_deref()),
            (Some("spotify:artist:a"), Some("spotify:album:x"))
        );
        assert_eq!(t.thumb, "https://img.test/300");
        for other in ["spotify:episode:e", "spotify:local:a:b:c:1", ""] {
            assert!(track(&json!({"uri": other, "name": "x"})).is_none(), "{other}");
        }
    }

    #[test]
    fn home_has_shelves_without_podcasts() {
        let playlist = json!({
            "uri": "spotify:playlist:p", "name": "Mix", "description": "With <a href=\"x\">Ann</a> &amp; more",
            "images": {"items": [{"sources": [{"width": null, "url": "https://img.test/p"}]}]},
        });
        let artist = json!({"uri": "spotify:artist:a", "profile": {"name": "Ann"}, "visuals": {"avatarImage": {"sources": pictures()}}});
        let show = json!({"uri": "spotify:show:s", "name": "Talk"});
        let v = json!({"home": {"sectionContainer": {"sections": {"items": [
            section("HomeShortsSectionData", Value::Null, json!([playlist])),
            section("HomeGenericSectionData", json!({"transformedLabel": "Made for you"}), json!([song(1), artist, show])),
            section("HomeGenericSectionData", json!({"transformedLabel": "Shows"}), json!([show])),
            section("Unknown", Value::Null, json!([song(2)])),
        ]}}}});
        let h = home(&v);
        assert_eq!(h.iter().map(|s| &*s.title).collect::<Vec<_>>(), ["Your shortcuts", "Made for you"]);
        let Item::Card(c) = &h[0].items[0] else { panic!() };
        assert_eq!((&*c.id, &*c.subtitle, &*c.thumb), ("spotify:playlist:p", "With Ann & more", "https://img.test/p"));
        assert_eq!(h[1].items.len(), 2);
        assert!(home(&json!({})).is_empty());
    }

    #[test]
    fn a_long_playlist_goes_on_where_it_stopped() {
        let piece = |n: u32| {
            let mut items: Vec<Value> = (0..n).map(|i| json!({"itemV2": {"data": song(i)}})).collect();
            // What cannot be played counts, or the next piece would begin too early.
            items[0] = json!({"itemV2": {"data": {"uri": "spotify:episode:e", "name": "x"}}});
            json!({"playlistV2": {"__typename": "Playlist", "name": "P", "ownerV2": {"data": {"name": "Ann"}},
                "content": {"totalCount": 5, "items": items}}})
        };
        let id = "spotify:playlist:p";
        let p = page(CardKind::Playlist, id, 0, &piece(3)).unwrap();
        assert_eq!((&*p.title, &*p.subtitle, p.tracks.len()), ("P", "Ann · 5 songs", 2));
        assert_eq!(p.more.as_deref(), Some("spotify:playlist:p#3"));
        assert_eq!(page(CardKind::Playlist, id, 3, &piece(2)).unwrap().more, None);
        let gone = page(CardKind::Playlist, id, 0, &json!({"playlistV2": {"__typename": "NotFound"}}));
        assert!(matches!(gone, Err(Error::Unplayable(_))));
    }

    #[test]
    fn an_album_an_artist_and_the_liked_songs() {
        let mut one = song(1);
        one.as_object_mut().unwrap().remove("albumOfTrack");
        let a = json!({"albumUnion": {"name": "A", "date": {"isoString": "1999-01-02T00:00:00Z"}, "coverArt": {"sources": pictures()},
            "artists": {"items": [{"profile": {"name": "Ann"}}]}, "tracksV2": {"totalCount": 1, "items": [{"track": one}]}}});
        let p = page(CardKind::Album, "spotify:album:a", 0, &a).unwrap();
        assert_eq!((&*p.title, &*p.subtitle), ("A", "Ann · 1999"));
        assert_eq!((&*p.tracks[0].album, &*p.tracks[0].thumb), ("A", "https://img.test/300"));

        let album = json!({"uri": "spotify:album:a", "name": "A", "date": {"year": 1999}});
        let a = json!({"artistUnion": {"profile": {"name": "Ann"}, "discography": {
            "topTracks": {"items": [{"track": song(1)}]}, "albums": {"items": [{"releases": {"items": [album]}}]}}}});
        let p = page(CardKind::Artist, "spotify:artist:a", 0, &a).unwrap();
        assert_eq!((p.tracks.len(), p.shelves.len(), &*p.shelves[0].title), (1, 1, "Albums"));
        assert!(matches!(&p.shelves[0].items[0], Item::Card(c) if c.subtitle == "1999"));

        let mut one = song(1);
        one.as_object_mut().unwrap().remove("uri");
        let l = json!({"me": {"library": {"tracks": {"totalCount": 2, "items": [
            {"track": {"_uri": "spotify:track:t1", "data": one}}]}}}});
        let p = page(CardKind::Playlist, LIKED, 0, &l).unwrap();
        assert_eq!((&*p.subtitle, p.more.as_deref()), ("2 songs", Some("spotify:collection:tracks#1")));
        assert_eq!((&*p.tracks[0].title, &*p.tracks[0].spotify), ("Song 1", "spotify:track:t1"));
    }

    #[test]
    fn a_library_is_sorted_by_what_its_entries_are() {
        let entry = |v: Value| json!({"item": {"data": v}});
        let v = json!({"me": {"libraryV3": {"totalCount": 9, "items": [
            entry(json!({"uri": "spotify:playlist:p", "name": "P", "ownerV2": {"data": {"name": "Ann"}}})),
            entry(json!({"uri": LIKED, "name": "Liked Songs"})),
            entry(json!({"uri": "spotify:album:a", "name": "A"})),
            entry(json!({"uri": "spotify:artist:b", "profile": {"name": "Bo"}})),
            entry(json!({"uri": "spotify:user:u:folder:f", "name": "Folder"})),
        ]}}});
        let mut all = Library::default();
        assert_eq!(library(&v, &mut all), (5, 9));
        assert_eq!(all.playlists.iter().map(|c| &*c.title).collect::<Vec<_>>(), ["Liked Songs", "P"]);
        assert_eq!((all.albums.len(), all.artists.len(), &*all.playlists[1].subtitle), (1, 1, "Ann"));
    }
}
