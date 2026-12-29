//! The app's connection to the pipe: a WebSocket through the same proxy and certificates as everything else.
//! What the apps say to each other is sealed before it gets here.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, protocol::WebSocketConfig};

use crate::{
    error::{Error, Result},
    net::{Http, Wire},
};

const PATIENCE: Duration = Duration::from_secs(10);
/// How long the last word may take.
const GOODBYE: Duration = Duration::from_secs(1);
const LONGEST: usize = 64 << 10;

/// What gives a room back to its host.
#[derive(Clone, PartialEq, Debug)]
pub struct Key {
    pub code: String,
    token: String,
}

/// Why the pipe lets somebody not in.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum No {
    /// No room has this code.
    Code,
    Full,
    /// Too many wrong codes.
    Wait,
    /// Another is the host by now.
    Taken,
    /// It did not answer, or not as a pipe does.
    Reach,
}

#[derive(PartialEq, Debug)]
pub enum Heard {
    /// To the host: who came, or left.
    Came(u16),
    Left(u16),
    /// The room has another code.
    Code(String),
    /// Another app is the host now, or the host is back: all keys are new.
    New,
    /// This app is the host now, of these friends.
    Host(Vec<u16>),
    /// From this friend, or from the host as 0.
    Said(u16, Vec<u8>),
}

pub struct Link {
    socket: WebSocket<Wire>,
    /// For the host.
    pub key: Option<Key>,
    /// This friend's number.
    pub number: u16,
    /// Who was there already when a host came back.
    pub here: Vec<u16>,
}

fn key(v: &Value) -> Option<Key> {
    Some(Key { code: v["code"].as_str()?.into(), token: v["token"].as_str()?.into() })
}

fn number(v: &Value) -> Option<u16> {
    v.as_u64().and_then(|n| u16::try_from(n).ok())
}

fn here(v: &Value) -> Vec<u16> {
    v["here"].as_array().map_or(vec![], |a| a.iter().filter_map(number).collect())
}

impl Link {
    /// Opens a room, or the one of `key` again.
    pub fn open(http: &Http, url: &str, key: Option<&Key>) -> std::result::Result<Link, No> {
        Link::start(
            http,
            url,
            key.map_or(json!({ "open": true }), |k| json!({ "open": true, "code": k.code, "token": k.token })),
        )
    }

    pub fn join(http: &Http, url: &str, code: &str) -> std::result::Result<Link, No> {
        Link::start(http, url, json!({ "join": code }))
    }

    fn start(http: &Http, url: &str, hello: Value) -> std::result::Result<Link, No> {
        let mut wire = http.wire(url).map_err(|_| No::Reach)?;
        wire.wait = PATIENCE;
        let config = WebSocketConfig::default()
            .read_buffer_size(4 << 10)
            .write_buffer_size(0)
            .max_message_size(Some(LONGEST))
            .max_frame_size(Some(LONGEST));
        let (mut socket, _) =
            tungstenite::client::client_with_config(url, wire, Some(config)).map_err(|_| No::Reach)?;
        socket.send(Message::text(hello.to_string())).map_err(|_| No::Reach)?;
        let answer = loop {
            if let Message::Text(t) = socket.read().map_err(|_| No::Reach)? {
                break serde_json::from_str::<Value>(&t).map_err(|_| No::Reach)?;
            }
        };
        if let Some(why) = answer["no"].as_str() {
            return Err(match why {
                "code" => No::Code,
                "full" => No::Full,
                "wait" => No::Wait,
                "taken" => No::Taken,
                _ => No::Reach,
            });
        }
        let link = Link { socket, key: key(&answer), number: number(&answer["in"]).unwrap_or(0), here: here(&answer) };
        if link.key.is_none() && link.number == 0 { Err(No::Reach) } else { Ok(link) }
    }

    /// The host says it `to` a friend; a friend always speaks to the host.
    pub fn say(&mut self, to: u16, sealed: &[u8]) -> Result<()> {
        let head = if self.key.is_some() { &to.to_be_bytes()[..] } else { &[] };
        self.socket.send(Message::binary([head, sealed].concat())).map_err(gone)
    }

    /// This friend takes part from now on, not only looks.
    pub fn take_part(&mut self) -> Result<()> {
        self.ask(json!({ "in": true }))
    }

    pub fn put_out(&mut self, friend: u16) -> Result<()> {
        self.ask(json!({ "out": friend }))
    }

    /// The host ends the room.
    pub fn end(&mut self) -> Result<()> {
        self.last(json!({ "end": true }))
    }

    /// The host goes, and leaves the room to the next.
    pub fn hand_over(&mut self) -> Result<()> {
        self.last(json!({ "go": true }))
    }

    fn ask(&mut self, what: Value) -> Result<()> {
        self.socket.send(Message::text(what.to_string())).map_err(gone)
    }

    /// The last word. It waits for the pipe to hang up: a connection that is dropped with something unread in it is cut,
    /// and what was said just before is lost.
    fn last(&mut self, what: Value) -> Result<()> {
        self.ask(what)?;
        self.socket.close(None).map_err(gone)?;
        self.socket.get_mut().wait = GOODBYE;
        let start = Instant::now();
        while start.elapsed() < GOODBYE && self.socket.read().is_ok() {}
        Ok(())
    }

    /// What came within `wait`. Something that makes no sense is left out.
    pub fn listen(&mut self, wait: Duration) -> Result<Option<Heard>> {
        self.socket.get_mut().wait = wait;
        let got = self.socket.read();
        self.socket.get_mut().wait = PATIENCE;
        match got {
            Ok(m) => Ok(self.read(m)),
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(gone(e)),
        }
    }

    fn read(&mut self, m: Message) -> Option<Heard> {
        match m {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(&t).ok()?;
                if v["host"] == true {
                    self.key = Some(key(&v)?);
                    return Some(Heard::Host(here(&v)));
                }
                if v["new"] == true {
                    return Some(Heard::New);
                }
                if let (Some(k), Some(code)) = (&mut self.key, v["code"].as_str()) {
                    k.code = code.into();
                    return Some(Heard::Code(code.into()));
                }
                number(&v["came"]).map(Heard::Came).or(number(&v["left"]).map(Heard::Left))
            }
            Message::Binary(b) if self.key.is_some() => {
                let (from, rest) = b.split_first_chunk::<2>()?;
                Some(Heard::Said(u16::from_be_bytes(*from), rest.to_vec()))
            }
            Message::Binary(b) => Some(Heard::Said(0, b.to_vec())),
            _ => None,
        }
    }
}

fn gone(_: tungstenite::Error) -> Error {
    Error::Net("the connection to the room was lost".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A pipe for one: it gives `answer` to the hello, then sends `then`, and hands back what it got.
    fn server(answer: &'static str, then: Vec<Message>) -> (String, std::thread::JoinHandle<Vec<Message>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", l.local_addr().unwrap());
        let run = move || {
            let mut s = tungstenite::accept(l.accept().unwrap().0).unwrap();
            let mut got = vec![s.read().unwrap()];
            s.send(Message::text(answer)).unwrap();
            // After the first wait has ended for nothing.
            std::thread::sleep(Duration::from_millis(150));
            then.into_iter().for_each(|m| s.send(m).unwrap());
            while let Ok(m) = s.read() {
                got.push(m);
            }
            got
        };
        (url, std::thread::spawn(run))
    }

    #[test]
    fn a_host_hears_who_and_speaks_to_one() {
        let then = vec![
            Message::text(r#"{"came":3}"#),
            Message::text(r#"{"dance":3}"#),
            Message::binary(b"\0\x03hi".to_vec()),
            Message::text(r#"{"code":"AAAAAA"}"#),
        ];
        let (url, server) = server(r#"{"code":"K7P2MX","token":"t"}"#, then);
        let mut l = Link::open(&Http::new(None).unwrap(), &url, None).unwrap();
        assert_eq!(l.key.as_ref().unwrap().code, "K7P2MX");
        assert_eq!(l.listen(Duration::from_millis(20)).unwrap(), None);
        let long = Duration::from_secs(5);
        assert_eq!(l.listen(long).unwrap(), Some(Heard::Came(3)));
        assert_eq!(l.listen(long).unwrap(), None);
        assert_eq!(l.listen(long).unwrap(), Some(Heard::Said(3, b"hi".to_vec())));
        assert_eq!(l.listen(long).unwrap(), Some(Heard::Code("AAAAAA".into())));
        l.say(3, b"yes").unwrap();
        drop(l);
        let got = server.join().unwrap();
        assert_eq!(got[0], Message::text(r#"{"open":true}"#));
        assert_eq!(got[1], Message::binary(b"\0\x03yes".to_vec()));
    }

    #[test]
    fn a_wrong_code_says_so() {
        let (url, _server) = server(r#"{"no":"code"}"#, vec![]);
        assert_eq!(Link::join(&Http::new(None).unwrap(), &url, "AAAAAA").err(), Some(No::Code));
    }

    #[test]
    fn a_broken_proxy_is_not_gone_around() {
        let (url, _server) = server(r#"{"code":"K7P2MX","token":"t"}"#, vec![]);
        assert_eq!(Link::open(&Http::new(Some("socks5://127.0.0.1:9")).unwrap(), &url, None).err(), Some(No::Reach));
    }
}
