//! Spotify's own web-player requests, made without a browser: the web session cookie is traded for
//! an access token with a TOTP code, and persisted GraphQL queries are asked with it.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sha1_smol::Sha1;

use crate::{
    error::{Error, Result},
    net::Http,
};

/// What the web player says it is.
const AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/138.0.0.0 Safari/537.36";
/// How long the newest TOTP secret is kept before the list is asked for again.
const NUANCE_FOR: Duration = Duration::from_secs(6 * 3600);
/// How long the newest query hashes are kept before the list is asked for again.
const HASHES_FOR: Duration = Duration::from_secs(300);
const MAX_ANSWER: u64 = 16 << 20;
const MAX_SMALL: u64 = 1 << 20;

/// Where each part of the web player's API is. Tests point all of them at one stand-in server.
#[derive(Clone)]
pub struct Endpoints {
    pub server_time: String,
    pub token: String,
    pub gql: String,
    pub nuances: String,
    pub hashes: String,
}

impl Default for Endpoints {
    fn default() -> Endpoints {
        Endpoints {
            server_time: "https://open.spotify.com/api/server-time".into(),
            token: "https://open.spotify.com/api/token".into(),
            gql: "https://api-partner.spotify.com/pathfinder/v2/query".into(),
            nuances:
                "https://gist.githubusercontent.com/sonic-liberation/22ed9c6ba463899e933427f7de1f0eef/raw/nuances.json"
                    .into(),
            hashes: "https://francescograzioso.github.io/Meld/spotify-gql-hashes.json".into(),
        }
    }
}

impl Endpoints {
    /// Every address under one server, as the tests' stand-in answers them.
    pub fn at(base: &str) -> Endpoints {
        Endpoints {
            server_time: format!("{base}/api/server-time"),
            token: format!("{base}/api/token"),
            gql: format!("{base}/pathfinder/v2/query"),
            nuances: format!("{base}/nuances.json"),
            hashes: format!("{base}/hashes.json"),
        }
    }
}

/// The persisted queries the app asks, with their hashes as they were when this was written:
/// `(operation, hash, previous hash)`. The list on GitHub is asked for when one is refused.
const BAKED: &[(&str, &str, &str)] = &[
    (
        "profileAttributes",
        "08ffb4730af3746e04a8301396f20875dbbce10c75243803091a9274eacc8ac0",
        "b197b5adb4b761690f76ad9d9fb278c14c14e7331f357c04a56e7001af7106e0",
    ),
    (
        "libraryV3",
        "390c78e5b951029bad359785e69b07b536a509c581cbcd0aded5e5067f187455",
        "973e511ca44261fda7eebac8b653155e7caee3675abb4fb110cc1b8c78b091c3",
    ),
    (
        "fetchPlaylist",
        "21ea11a6ac75a5f3e01fd365d29c18e0a4a8b7dc09f89bbb5d73910190c6acaf",
        "8964e8eafb21aa992a7d951d256d83285c04be2105d209262901de70cb97584a",
    ),
    ("fetchLibraryTracks", "087278b20b743578a6262c2b0b4bcd20d879c503cc359a2285baf083ef944240", ""),
    (
        "queryArtistOverview",
        "eafb1620d783ece118e72fbfede2b0064483e029d3c1aafafa1c2de0e25a89e7",
        "9f8134ef565e78621f1e1793555bd6633c5ac144ae0f89604ed3ae3f80b3c8e6",
    ),
    (
        "getAlbum",
        "0b6ce3511e1b02e4a40fa95440f992acbe85080eb308af9194322d708fc1914f",
        "11c9cad9cb24c4f9e25ef9456f68621cfd6006a90f679e729c1d2f2fd70dfe16",
    ),
    ("queryAlbumTracks", "0b6ce3511e1b02e4a40fa95440f992acbe85080eb308af9194322d708fc1914f", ""),
    (
        "home",
        "5fb7da7a03ee2776c0670856609cb85a189a3cecc36cc160b91cde79063b9cf1",
        "76243c78b0e20ecdbe41b794dec8cbe73f75e585b0a7201b8d2e84578412847a",
    ),
    (
        "searchDesktop",
        "db61238974d27839a136c9dc02bfdbe3fab7635f21cf85976ebff9a1ee281345",
        "4801118d4a100f756e833d33984436a3899cff359c532f8fd3aaf174b60b3b49",
    ),
];

/// The TOTP secret and its version as they were when this was written; the list on GitHub is asked
/// for first, and this is what the token call uses if it cannot be reached.
const BAKED_SECRET: (&str, u32) =
    ("GM3TMMJTGYZTQNZVGM4DINJZHA4TGOBYGMZTCMRTGEYDSMJRHE4TEOBUG4YTCMRUGQ4DQOJUGQYTAMRRGA2TCMJSHE3TCMBY", 61);

#[derive(Clone)]
struct Hash {
    now: String,
    prev: String,
}

struct CachedToken {
    access: String,
    until_ms: i64,
}

pub struct Api {
    http: Http,
    cookie: Mutex<Option<String>>,
    endpoints: Endpoints,
    token: Mutex<Option<CachedToken>>,
    hashes: Mutex<HashMap<String, Hash>>,
    nuance: Mutex<Option<(String, u32, Instant)>>,
    synced: Mutex<Option<Instant>>,
}

impl Api {
    /// The real Spotify, with the web session cookie `sp_dc` when somebody is signed in, or none
    /// for what Spotify answers without an account.
    pub fn new(http: Http, cookie: Option<String>) -> Api {
        Api::with(http, cookie, Endpoints::default())
    }

    pub fn with(http: Http, cookie: Option<String>, endpoints: Endpoints) -> Api {
        let hashes = BAKED
            .iter()
            .map(|(op, now, prev)| ((*op).to_string(), Hash { now: (*now).to_string(), prev: (*prev).to_string() }))
            .collect();
        Api {
            http,
            cookie: Mutex::new(cookie.filter(|c| !c.is_empty())),
            endpoints,
            token: Mutex::default(),
            hashes: Mutex::new(hashes),
            nuance: Mutex::default(),
            synced: Mutex::default(),
        }
    }

    pub fn has_cookie(&self) -> bool {
        self.cookie.lock().unwrap().is_some()
    }

    /// Another cookie, or none: the token it was given is no longer used.
    pub fn set_cookie(&self, cookie: Option<String>) {
        *self.cookie.lock().unwrap() = cookie.filter(|c| !c.is_empty());
        *self.token.lock().unwrap() = None;
    }

    /// Spotify's clock, which the TOTP code is counted on; this computer's when it cannot be read.
    pub fn server_time(&self) -> i64 {
        let headers = [("User-Agent", AGENT.to_string()), ("Accept", "application/json".to_string())];
        let now = now_ms() / 1000;
        match self.http.get(&self.endpoints.server_time, &headers, MAX_SMALL) {
            Ok((200, body)) => serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["serverTime"].as_i64())
                .filter(|t| *t > 0)
                .unwrap_or(now),
            _ => now,
        }
    }

    /// The access token, renewed when it has run out or `fresh` says so. A cookie that Spotify
    /// turns away gives `NoSpotify`.
    fn token(&self, fresh: bool) -> Result<String> {
        let now = now_ms();
        if !fresh {
            let used = self.token.lock().unwrap();
            if let Some(t) = used.as_ref()
                && t.until_ms - now > 60_000
            {
                return Ok(t.access.clone());
            }
        }
        let (secret, ver) = self.nuance();
        let code = totp(&secret, self.server_time())?;
        let sep = if self.endpoints.token.contains('?') { '&' } else { '?' };
        let url = format!(
            "{}{sep}reason=transport&productType=web-player&totp={code}&totpServer={code}&totpVer={ver}",
            self.endpoints.token
        );
        let mut headers = vec![
            ("User-Agent", AGENT.to_string()),
            ("Accept", "application/json".to_string()),
            ("Origin", "https://open.spotify.com".to_string()),
            ("Referer", "https://open.spotify.com/".to_string()),
        ];
        let cookie = self.cookie.lock().unwrap().clone();
        if let Some(c) = &cookie {
            headers.push(("Cookie", format!("sp_dc={c}")));
        }
        let (status, body) = self.http.get(&url, &headers, MAX_SMALL)?;
        match status {
            200 => {}
            401 | 403 => return Err(Error::NoSpotify),
            // A cookie that is no longer accepted is sent elsewhere.
            300..=399 if cookie.is_some() => return Err(Error::NoSpotify),
            429 => return Err(Error::Refused("Spotify asks to wait a moment. Try again shortly.".into())),
            other => return Err(trouble(other)),
        }
        let answer: Value = serde_json::from_slice(&body).map_err(|_| Error::Parse("Spotify's token answer"))?;
        let access = answer["accessToken"].as_str().unwrap_or("").to_string();
        let anonymous = answer["isAnonymous"].as_bool().unwrap_or(false);
        // Anonymous is what Spotify answers when no cookie was sent. With one sent it means the
        // cookie is no longer accepted.
        if access.is_empty() || (anonymous && cookie.is_some()) {
            return Err(Error::NoSpotify);
        }
        let until_ms = answer["accessTokenExpirationTimestampMs"].as_i64().unwrap_or_else(|| now_ms() + 30 * 60_000);
        *self.token.lock().unwrap() = Some(CachedToken { access: access.clone(), until_ms });
        Ok(access)
    }

    /// The TOTP secret the web player's page is built with, from the list on GitHub or the baked one.
    fn nuance(&self) -> (String, u32) {
        if let Some((s, v, at)) = &*self.nuance.lock().unwrap()
            && at.elapsed() < NUANCE_FOR
        {
            return (s.clone(), *v);
        }
        if let Some((s, v)) = self.fetch_nuances() {
            *self.nuance.lock().unwrap() = Some((s.clone(), v, Instant::now()));
            return (s, v);
        }
        if let Some((s, v, _)) = &*self.nuance.lock().unwrap() {
            return (s.clone(), *v);
        }
        (BAKED_SECRET.0.to_string(), BAKED_SECRET.1)
    }

    fn fetch_nuances(&self) -> Option<(String, u32)> {
        let headers = [("User-Agent", AGENT.to_string()), ("Accept", "application/json".to_string())];
        let (200, body) = self.http.get(&self.endpoints.nuances, &headers, MAX_SMALL).ok()? else {
            return None;
        };
        let list: Vec<Value> = serde_json::from_slice(&body).ok()?;
        list.iter()
            .filter_map(|n| {
                let s = n["s"].as_str().filter(|s| !s.is_empty())?;
                Some((s.to_string(), n["v"].as_u64()? as u32))
            })
            .max_by_key(|(_, v)| *v)
    }

    fn hash(&self, op: &str) -> Option<(String, String)> {
        let all = self.hashes.lock().unwrap();
        let h = all.get(op)?;
        Some((h.now.clone(), h.prev.clone()))
    }

    /// Asks the list on GitHub for newer hashes. Answers whether anything changed.
    fn sync_hashes(&self) -> bool {
        let mut synced = self.synced.lock().unwrap();
        if synced.is_some_and(|t: Instant| t.elapsed() < HASHES_FOR) {
            return false;
        }
        *synced = Some(Instant::now());
        drop(synced);
        let headers = [("User-Agent", AGENT.to_string()), ("Accept", "application/json".to_string())];
        let Ok((200, body)) = self.http.get(&self.endpoints.hashes, &headers, MAX_SMALL) else {
            return false;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&body) else { return false };
        let Some(ops) = v["operations"].as_object() else { return false };
        let mut all = self.hashes.lock().unwrap();
        let mut changed = false;
        for (op, e) in ops {
            let hash = e["hash"].as_str().unwrap_or("");
            let status = e["status"].as_str().unwrap_or("");
            if hash.is_empty() || (!status.is_empty() && status != "verified") {
                continue;
            }
            let cur = all.get(op).cloned();
            if cur.as_ref().is_some_and(|c| c.now == hash) {
                continue;
            }
            let prev = e["previous_hash"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(String::from)
                .or_else(|| cur.as_ref().map(|c| c.now.clone()))
                .unwrap_or_default();
            all.insert(op.clone(), Hash { now: hash.to_string(), prev });
            changed = true;
        }
        changed
    }

    /// One step toward the working hash after a refusal: the previous one, then the list on GitHub.
    fn next_hash(
        &self,
        op: &str,
        hash: &mut String,
        prev: &mut String,
        prev_tried: &mut bool,
        synced: &mut bool,
    ) -> Result<()> {
        if !*prev_tried && !prev.is_empty() && prev != hash {
            *prev_tried = true;
            *hash = prev.clone();
            return Ok(());
        }
        if !*synced {
            *synced = true;
            let before = hash.clone();
            if self.sync_hashes()
                && let Some((now, back)) = self.hash(op)
                && now != before
            {
                *hash = now;
                *prev = back;
                return Ok(());
            }
        }
        Err(Error::Refused("Spotify changed how it answers. Please try again in a moment.".into()))
    }

    /// One persisted GraphQL query, and its `data`.
    pub fn gql(&self, op: &str, vars: Value) -> Result<Value> {
        let (mut hash, mut prev) =
            self.hash(op).ok_or_else(|| Error::Refused(format!("Spotify has nothing called “{op}”.")))?;
        let (mut prev_tried, mut synced, mut refreshed, mut waited) = (false, false, false, false);
        let mut force_token = false;
        for _ in 0..8 {
            let token = self.token(force_token)?;
            force_token = false;
            let body = json!({
                "variables": vars,
                "operationName": op,
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": hash}},
            });
            let headers = [
                ("Authorization", format!("Bearer {token}")),
                ("app-platform", "WebPlayer".to_string()),
                ("Origin", "https://open.spotify.com".to_string()),
                ("Referer", "https://open.spotify.com/".to_string()),
                ("User-Agent", AGENT.to_string()),
                ("Accept", "application/json".to_string()),
            ];
            let (status, retry_after, bytes) = self.http.post_raw(&self.endpoints.gql, &headers, &body, MAX_ANSWER)?;
            if status == 200 {
                let answer: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Parse("Spotify's answer"))?;
                if let Some(msg) = answer.pointer("/errors/0/message").and_then(Value::as_str) {
                    let lower = msg.to_lowercase();
                    if lower.contains("persistedquerynotfound") || lower.contains("persisted query") {
                        self.next_hash(op, &mut hash, &mut prev, &mut prev_tried, &mut synced)?;
                        continue;
                    }
                    if lower.contains("unauthor") || lower.contains("access token") || lower.contains("invalid token") {
                        if !refreshed {
                            refreshed = true;
                            force_token = true;
                            continue;
                        }
                        return Err(Error::NoSpotify);
                    }
                    return Err(Error::Refused(format!("Spotify said: {msg}")));
                }
                return Ok(answer.get("data").cloned().unwrap_or(Value::Null));
            }
            match status {
                401 | 403 if !refreshed => {
                    refreshed = true;
                    force_token = true;
                }
                412 => self.next_hash(op, &mut hash, &mut prev, &mut prev_tried, &mut synced)?,
                429 if !waited => {
                    waited = true;
                    let wait = retry_after.unwrap_or(2).clamp(1, 30);
                    std::thread::sleep(Duration::from_secs(wait));
                }
                401 => return Err(Error::NoSpotify),
                other => return Err(trouble(other)),
            }
        }
        Err(Error::Refused("Spotify did not answer. Try again in a moment.".into()))
    }
}

fn trouble(status: u16) -> Error {
    Error::Refused(format!("Spotify answered HTTP {status}. Please try again later."))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A 6-digit RFC 6238 code: HMAC-SHA1 over 30-second steps of a base32 secret.
pub fn totp(secret: &str, unix_sec: i64) -> Result<String> {
    let key = base32(secret).ok_or(Error::Parse("Spotify's TOTP secret"))?;
    if key.is_empty() {
        return Err(Error::Parse("Spotify's TOTP secret"));
    }
    let step = (unix_sec.max(0) as u64) / 30;
    let mac = hmac_sha1(&key, &step.to_be_bytes());
    let off = usize::from(mac[19] & 0x0f);
    let code = (u32::from(mac[off] & 0x7f) << 24)
        | (u32::from(mac[off + 1]) << 16)
        | (u32::from(mac[off + 2]) << 8)
        | u32::from(mac[off + 3]);
    Ok(format!("{:06}", code % 1_000_000))
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha1::new();
        h.update(key);
        block[..20].copy_from_slice(&h.digest().bytes());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(&block.map(|b| b ^ 0x36));
    inner.update(msg);
    let inside = inner.digest().bytes();
    let mut outer = Sha1::new();
    outer.update(&block.map(|b| b ^ 0x5c));
    outer.update(&inside);
    outer.digest().bytes()
}

/// Base32 as RFC 4648 has it, without the padding, and with spaces allowed.
fn base32(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut have = 0u32;
    for c in s.chars() {
        let c = c.to_ascii_uppercase();
        if c == '=' || c.is_whitespace() {
            continue;
        }
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return None,
        };
        bits = (bits << 5) | v;
        have += 5;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
            bits &= (1 << have) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testserver::{Resp, TestServer};

    /// `12345678901234567890` in base32, the RFC 6238 test key.
    const RFC_KEY: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    fn no_proxy() -> Http {
        Http::new(None).unwrap()
    }

    #[test]
    fn totp_is_the_rfc_6238_one() {
        for (secs, code) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(totp(RFC_KEY, secs).unwrap(), code, "{secs}");
        }
        // Lower case, spaces and padding are no trouble; other letters are.
        assert_eq!(totp("gezd gnbv gy3t qojq gezd gnbv gy3t qojq====", 59).unwrap(), "287082");
        assert!(totp("not base32!", 59).is_err());
        assert!(totp("", 59).is_err());
    }

    #[test]
    fn the_token_call_carries_the_totp_the_clock_and_the_cookie() {
        let s = TestServer::start(|r| {
            if r.path.starts_with("/api/server-time") {
                Resp::json(&json!({"serverTime": 59}))
            } else if r.path.starts_with("/nuances.json") {
                Resp::json(&json!([{"s": RFC_KEY, "v": 61}]))
            } else if r.path.starts_with("/api/token") {
                Resp::json(&json!({
                    "accessToken": "TOKEN1",
                    "isAnonymous": false,
                    "accessTokenExpirationTimestampMs": 4_000_000_000_000i64,
                }))
            } else {
                Resp::new(404, "")
            }
        });
        let api = Api::with(no_proxy(), Some("spdcvalue".into()), Endpoints::at(&s.base));
        assert_eq!(api.token(false).unwrap(), "TOKEN1");
        assert_eq!(api.token(false).unwrap(), "TOKEN1", "the token is kept until it runs out");
        let asked = s.requests("/api/token");
        assert_eq!(asked.len(), 1);
        let path = &asked[0].path;
        for part in ["totp=287082", "totpServer=287082", "totpVer=61", "reason=transport", "productType=web-player"] {
            assert!(path.contains(part), "{path} lacks {part}");
        }
        assert_eq!(asked[0].headers.get("cookie").map(String::as_str), Some("sp_dc=spdcvalue"));
        assert_eq!(s.count("/api/server-time"), 1);
    }

    #[test]
    fn an_anonymous_token_is_only_for_no_cookie_at_all() {
        let s = TestServer::start(|r| {
            if r.path.starts_with("/api/server-time") {
                Resp::json(&json!({"serverTime": 59}))
            } else if r.path.starts_with("/nuances.json") {
                Resp::json(&json!([{"s": RFC_KEY, "v": 61}]))
            } else if r.path.starts_with("/api/token") {
                Resp::json(&json!({"accessToken": "ANON", "isAnonymous": true}))
            } else {
                Resp::new(404, "")
            }
        });
        let stale = Api::with(no_proxy(), Some("old-cookie".into()), Endpoints::at(&s.base));
        assert!(matches!(stale.token(false), Err(Error::NoSpotify)));
        let none = Api::with(no_proxy(), None, Endpoints::at(&s.base));
        assert_eq!(none.token(false).unwrap(), "ANON");
        assert!(!none.has_cookie());
    }

    #[test]
    fn the_baked_secret_is_used_when_the_list_cannot_be_read() {
        let want = totp(BAKED_SECRET.0, 1_700_000_000).unwrap();
        let s = TestServer::start(move |r| {
            if r.path.starts_with("/api/server-time") {
                Resp::json(&json!({"serverTime": 1_700_000_000}))
            } else if r.path.starts_with("/nuances.json") {
                Resp::new(404, "")
            } else if r.path.starts_with("/api/token") {
                assert!(r.path.contains(&format!("totp={want}")) && r.path.contains("totpVer=61"), "{}", r.path);
                Resp::json(&json!({"accessToken": "T"}))
            } else {
                Resp::new(404, "")
            }
        });
        let api = Api::with(no_proxy(), None, Endpoints::at(&s.base));
        assert_eq!(api.token(false).unwrap(), "T");
    }

    #[test]
    fn a_refused_query_tries_the_old_hash_then_the_list_and_a_new_token() {
        use std::sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        };
        let tokens = Arc::new(AtomicU32::new(0));
        let tok = tokens.clone();
        let s = TestServer::start(move |r| {
            if r.path.starts_with("/api/server-time") {
                Resp::json(&json!({"serverTime": 59}))
            } else if r.path.starts_with("/nuances.json") {
                Resp::json(&json!([{"s": RFC_KEY, "v": 61}]))
            } else if r.path.starts_with("/api/token") {
                let n = tok.fetch_add(1, Ordering::SeqCst) + 1;
                Resp::json(&json!({
                    "accessToken": format!("T{n}"),
                    "accessTokenExpirationTimestampMs": 4_000_000_000_000i64,
                }))
            } else if r.path.starts_with("/hashes.json") {
                Resp::json(&json!({"operations": {
                    "home": {"hash": "NEW", "previous_hash": "", "status": "verified"},
                    "other": {"hash": "IGNORED", "previous_hash": "", "status": "not_in_bundle"},
                }}))
            } else if r.path.starts_with("/pathfinder") {
                let body = r.json();
                let hash = body.pointer("/extensions/persistedQuery/sha256Hash").and_then(Value::as_str).unwrap_or("");
                let bearer = r.headers.get("authorization").cloned().unwrap_or_default();
                if bearer == "Bearer T1" {
                    Resp::new(401, "")
                } else if hash != "NEW" {
                    Resp::new(412, r#"{"errors":[{"message":"PersistedQueryNotFound"}]}"#)
                } else {
                    Resp::new(200, r#"{"data":{"home":{"ok":true}}}"#)
                }
            } else {
                Resp::new(404, "")
            }
        });
        let api = Api::with(no_proxy(), Some("c".into()), Endpoints::at(&s.base));
        assert_eq!(api.gql("home", json!({"facet": ""})).unwrap(), json!({"home": {"ok": true}}));
        let gql = s.requests("/pathfinder");
        assert_eq!(gql.len(), 4, "401, then the baked hash, its previous, and the list's");
        let hash_of = |i: usize| {
            gql[i]
                .json()
                .pointer("/extensions/persistedQuery/sha256Hash")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        assert!(hash_of(0).starts_with("5fb7da") && hash_of(0) == hash_of(1), "{:?}", hash_of(0));
        assert!(hash_of(2).starts_with("76243c"));
        assert_eq!(hash_of(3), "NEW");
        assert_eq!(gql[3].headers.get("authorization").map(String::as_str), Some("Bearer T2"));
        assert_eq!(gql[3].headers.get("app-platform").map(String::as_str), Some("WebPlayer"));
        assert_eq!(gql[3].json()["operationName"], json!("home"));
        assert_eq!(s.count("/api/token"), 2);
        assert_eq!(s.count("/hashes.json"), 1);
        assert!(matches!(api.gql("nope", json!({})), Err(Error::Refused(_))));
        api.set_cookie(None);
        assert!(!api.has_cookie());
    }
}
