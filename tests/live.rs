//! Against YouTube itself. Runs only with NADAVORIA_LIVE=1.

use std::sync::Arc;

use nadavoria::{
    cache::Cache,
    catalog::{Catalog, SignedOut},
    decode::Decoder,
    fallback::{self, YtDlp},
    formats::Quality,
    innertube::InnerTube,
    lyrics,
    model::{CardKind, Filter, Item, Track},
    net::{Http, Origins},
    resolver::{Resolved, Resolver},
    romaji::Reader,
    shop,
    skips::Skips,
};

fn live() -> Option<Arc<InnerTube>> {
    if std::env::var("NADAVORIA_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set NADAVORIA_LIVE=1");
        return None;
    }
    Some(Arc::new(InnerTube::new(Http::new(None).unwrap(), Origins::default())))
}

#[test]
fn resolves_and_serves_ranges() {
    let Some(yt) = live() else { return };
    let r = Resolver::new(yt, Quality::Best);
    let Resolved::File(s) = r.resolve("dQw4w9WgXcQ").unwrap() else { panic!("live?") };
    assert_eq!(s.itag, 251);
    assert_eq!(r.range(&s, 0, 1023).unwrap().len(), 1024);
}

#[test]
fn searches_and_opens_an_album() {
    let Some(yt) = live() else { return };
    let c = Catalog::new(yt, Arc::new(SignedOut));
    assert!(c.search("Tulus", Filter::Songs).unwrap().len() >= 10);
    let album = c.open(CardKind::Album, "MPREb_FhFNL0RYk0k").unwrap();
    assert!(!album.title.is_empty() && album.tracks.iter().all(|t| !t.title.is_empty() && t.duration_s > 0));
    assert!(!c.home().unwrap().is_empty());
}

#[test]
fn a_radio_goes_on() {
    let Some(yt) = live() else { return };
    let c = Catalog::new(yt, Arc::new(SignedOut));
    let first = c.radio("c-ds99A_T-M").unwrap();
    assert!(first.len() >= 20 && first[0].video_id == "c-ds99A_T-M");
    assert!(
        first.iter().all(|t| !t.title.is_empty() && !t.artist.is_empty() && t.duration_s > 0 && !t.thumb.is_empty())
    );
    let second = c.radio(&first.last().unwrap().video_id).unwrap();
    assert!(second.iter().filter(|t| first.iter().all(|f| f.video_id != t.video_id)).count() >= 10);
}

#[test]
fn lyrics_begin_when_the_singer_does() {
    let Some(yt) = live() else { return };
    let c = Catalog::new(yt.clone(), Arc::new(SignedOut));
    // LRCLIB alone has these late, or with several lines in one.
    for (song, from, lines) in [("Feast o,Tuan", 34, 40), ("Dewa 19 Kangen", 14, 30)] {
        let found = c.search(song, Filter::Songs).unwrap();
        let Some(Item::Track(t)) = found.first() else { panic!("no {song}") };
        let l = lyrics::fetch(&yt, t).unwrap().unwrap();
        let first = l.lines.iter().find(|l| !l.text.is_empty()).unwrap().at_ms / 1000;
        assert!(l.synced && first.abs_diff(from) <= 1 && l.lines.len() >= lines, "{song}: {} at {first} s", l.source);
    }
}

#[test]
fn lyrics_of_a_video_wait_for_its_intro() {
    let Some(yt) = live() else { return };
    // The songs begin at 34.3 and 13.3 s; the videos of them 11.7 and 18.2 s later.
    for (id, artist, title, at) in
        [("9sBktY09RpU", "Feast", "o,Tuan", 46_000), ("9II3OGZETo4", "Tulus", "Hati-Hati di Jalan", 31_500)]
    {
        let t = Track { video_id: id.into(), title: title.into(), artist: artist.into(), ..Track::default() };
        let l = lyrics::fetch(&yt, &t).unwrap().unwrap();
        assert!(l.synced && l.lines[0].at_ms.abs_diff(at) < 500, "{title}: {} {:?}", l.source, l.lines[0]);
    }
}

#[test]
fn seeks_in_a_real_file_land_on_target() {
    let Some(yt) = live() else { return };
    let dir = tempfile::tempdir().unwrap();
    let cache = Cache::open(dir.path(), 1 << 30).unwrap();
    let resolver = Arc::new(Resolver::new(yt, Quality::Best));
    let t = Track { video_id: "dQw4w9WgXcQ".into(), ..Track::default() };
    let f = cache.track(&t, &resolver).unwrap();
    let g = f.clone();
    let mut d = Decoder::open(Box::new(move || Box::new(g.reader(Arc::default()))), f.container()).unwrap();
    let to = std::time::Duration::from_secs(100);
    assert!(to - d.seek(to).unwrap() < std::time::Duration::from_millis(30));
    let (mut buf, mut n) = (vec![], 0);
    while d.next(&mut buf).unwrap() {
        n += buf.len() / 2;
    }
    let left = n as f64 / d.rate() as f64;
    let want = f.duration_ms() as f64 / 1000.0 - 100.0;
    assert!((left - want).abs() < 0.1, "{left} s left, not {want}");
}

#[test]
fn yt_dlp_finds_what_the_player_api_does_not_give() {
    let Some(_) = live() else { return };
    let Some(ytdlp) = YtDlp::find(None) else {
        eprintln!("skipped: no yt-dlp");
        return;
    };
    // Nothing answers there.
    let dead = Origins { www: "http://127.0.0.1:9".into(), ..Origins::default() };
    let mut r = Resolver::new(Arc::new(InnerTube::new(Http::new(None).unwrap(), dead)), Quality::Best);
    r.ytdlp = ytdlp.into();
    let Resolved::File(s) = r.resolve("dQw4w9WgXcQ").unwrap() else { panic!("live?") };
    assert_eq!((s.client, r.range(&s, 0, 1023).unwrap().len()), ("yt-dlp", 1024));
}

#[test]
fn yt_dlp_can_be_fetched() {
    let Some(_) = live() else { return };
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("yt-dlp.exe");
    fallback::renew(&Http::new(None).unwrap(), &exe).unwrap();
    assert!(std::process::Command::new(&exe).arg("--version").output().unwrap().status.success());
}

#[test]
fn the_shop_answers() {
    let Some(_) = live() else { return };
    let http = Http::new(None).unwrap();
    let offers = shop::offers(&http).unwrap();
    assert_eq!(offers.len(), 12);
    let o = offers.iter().find(|o| o.id == "papercut-light").unwrap();
    let d = tempfile::tempdir().unwrap();
    assert_eq!(shop::fetch(&http, d.path(), o, |_| ()).unwrap().id, o.id);
}

#[test]
fn japanese_is_read() {
    let Some(_) = live() else { return };
    let (d, http) = (tempfile::tempdir().unwrap(), Http::new(None).unwrap());
    let r = Reader::open(&http, &d.path().join("dictionary")).unwrap();
    for (line, want) in [
        ("君の名前は、東京で baby!", "kimi no namae wa, toukyou de baby!"),
        ("スーパーマーケットへ行きましょう！", "suupaamaaketto e ikimashou!"),
        ("今夜、二人っきりで", "kon'ya, futarikkiri de"),
        ("喜びを分け合って", "yorokobi o wakeatte"),
        ("水を飲んだ", "mizu o nonda"),
        ("一人で 二人称", "hitori de nininshou"),
        ("Whatever you say 君を思う", "Whatever you say kimi o omou"),
        ("ほら say \"no\" ba-ba-baby (oh-oh)", "hora say \"no\" ba-ba-baby (oh-oh)"),
        ("don't 泣かないで I'm here", "don't nakanaide I'm here"),
        ("100年 ＬＯＶＥ", "100nen LOVE"),
        ("babyは「Love」を", "baby wa \"Love\" o"),
        ("only words", ""),
    ] {
        assert_eq!(r.read(line), want);
    }
    // As a power cut may leave it.
    drop(r);
    let dir = d.path().join("dictionary");
    for file in ["matrix.mtx", "dict.vals"] {
        drop(Reader::open(&http, &dir).unwrap());
        let long = std::fs::metadata(dir.join(file)).unwrap().len();
        std::fs::write(dir.join(file), vec![0; long as usize]).unwrap();
        assert!(Reader::open(&http, &dir).is_err(), "{file}");
        assert!(!dir.exists(), "the next try gets it anew");
    }
}

/// Spotify's own web player, asked without a browser. Signed out, its home sections still arrive.
#[test]
fn spotify_answers_without_a_browser() {
    use nadavoria::spotify::{Library, api::Api, parse};
    use serde_json::{Value, json};
    if live().is_none() {
        return;
    }
    let api = Api::new(Http::new(None).unwrap(), None);
    let gql = |op: &str, vars: Value| api.gql(op, vars).unwrap();
    let home = gql(
        "home",
        json!({
            "homeEndUserIntegration": "INTEGRATION_WEB_PLAYER",
            "timeZone": "UTC",
            "sp_t": "",
            "facet": "",
            "sectionItemsLimit": 20,
            "includeEpisodeContentRatingsV2": false,
        }),
    );
    let sections = home.pointer("/home/sectionContainer/sections/items").and_then(Value::as_array);
    assert!(sections.is_some_and(|s| !s.is_empty()), "home sections");
    let id = "spotify:playlist:37i9dQZF1DX4o1oenSJRJd";
    let playlist = |from: u32| {
        parse::page(
            CardKind::Playlist,
            id,
            from,
            &gql("fetchPlaylist", json!({"uri": id, "offset": from, "limit": 100, "enableWatchFeedEntrypoint": false})),
        )
    };
    let first = playlist(0).unwrap();
    assert!(first.tracks.len() >= 50, "{} songs", first.tracks.len());
    let at: u32 = first.more.as_deref().unwrap().rsplit_once('#').unwrap().1.parse().unwrap();
    let rest = playlist(at).unwrap();
    assert!(rest.tracks.len() >= 50 && rest.tracks[0] != first.tracks[0]);
    assert!(rest.tracks.iter().all(|t| t.duration_s > 0 && t.thumb.starts_with("https://") && !t.artist.is_empty()));
    let album = "spotify:album:4aawyAB9vmqN3uQ7FjRGTy";
    let p = parse::page(
        CardKind::Album,
        album,
        0,
        &gql("getAlbum", json!({"uri": album, "locale": "", "offset": 0, "limit": 50})),
    )
    .unwrap();
    assert!(p.tracks.len() > 10);
    // More of an album: the app asks for the songs after the first page.
    let at = 5u32;
    let more = parse::page(
        CardKind::Album,
        album,
        at,
        &gql("queryAlbumTracks", json!({"uri": album, "locale": "", "offset": at, "limit": 50})),
    )
    .unwrap();
    assert_eq!(more.tracks.len(), p.tracks.len() - at as usize);
    assert_ne!(more.tracks[0].title, p.tracks[0].title);
    let artist = "spotify:artist:06HL4z0CvFAxyc27GXpf02";
    let p = parse::page(CardKind::Artist, artist, 0, &gql("queryArtistOverview", json!({"uri": artist, "locale": ""})))
        .unwrap();
    assert!(p.tracks.len() >= 5 && p.shelves.len() >= 2);
    assert_eq!(parse::library(&Value::Null, &mut Library::default()), (0, 0));
    let catalog = Catalog::new(live().unwrap(), Arc::new(SignedOut));
    let songs = move |q: &str| {
        let track = |i| if let Item::Track(t) = i { Some(t) } else { None };
        Ok(catalog.search(q, Filter::Songs)?.into_iter().filter_map(track).collect())
    };
    let d = tempfile::tempdir().unwrap();
    let m = nadavoria::matching::Matcher::open(d.path().join("matches.json"), Box::new(songs));
    let found = first.tracks.iter().take(10).filter(|t| {
        let f = m.find(t);
        println!(
            "{} - {} ({} s): {:?}",
            t.artist,
            t.title,
            t.duration_s,
            f.as_ref().map(|f| (&f.video_id, f.duration_s))
        );
        f.is_ok()
    });
    // YouTube Music leaves others out of its answers each time.
    assert!(found.count() >= 6);
}

/// A room's connection waits for nothing again and again, and must still work after that under TLS.
#[test]
fn a_tls_wire_survives_waiting_for_nothing() {
    use std::io::{ErrorKind, Read, Write};
    if live().is_none() {
        return;
    }
    let mut wire = Http::new(None).unwrap().wire("wss://www.youtube.com/").unwrap();
    let mut some = [0; 1024];
    wire.wait = std::time::Duration::from_millis(50);
    for _ in 0..5 {
        assert_eq!(wire.read(&mut some).unwrap_err().kind(), ErrorKind::WouldBlock);
    }
    wire.wait = std::time::Duration::from_secs(10);
    wire.write_all(b"GET /robots.txt HTTP/1.1\r\nHost: www.youtube.com\r\nConnection: close\r\n\r\n").unwrap();
    let n = wire.read(&mut some).unwrap();
    assert!(some[..n].starts_with(b"HTTP/1.1 "), "{n}");
}

#[test]
fn finds_what_is_not_music() {
    let Some(yt) = live() else { return };
    let d = tempfile::tempdir().unwrap();
    let c = Catalog::new(yt.clone(), Arc::new(SignedOut));
    let song = |i| if let Item::Track(t) = i { Some(t) } else { None };
    let search = move |q: &str| Ok(c.search(q, Filter::Songs)?.into_iter().filter_map(song).collect());
    let skips = Skips::open(yt, d.path().join("skips.json"), Box::new(search));
    let video = |id: &str, title: &str, artist: &str| Track {
        video_id: id.into(),
        title: title.into(),
        artist: artist.into(),
        thumb: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
        ..Track::default()
    };
    let song = skips.song(&video("y_foL31LnYo", "Menari-nari", "Raim Laode")).unwrap();
    assert!(song.is_some_and(|s| s.duration_s < 300));
    // Under another name it has no song, so its marks are asked for.
    assert!(!skips.about(&video("Nskf70DMR60", "No song has this name", "eńau")).marks.is_empty());
}
