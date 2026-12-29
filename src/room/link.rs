//! The app's connection to the pipe: a WebSocket through the same proxy and certificates as everything else.
//! shortcut: the pipe can still read what goes by; encryption comes with step 1, before anybody uses it.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, protocol::WebSocketConfig};

use super::{Micros, Place};
use crate::{
    blend::Blend,
    error::{Error, Result},
    net::{Http, Wire},
};

const PATIENCE: Duration = Duration::from_secs(10);
const LONGEST: usize = 64 << 10;

/// What the apps say to each other.
#[derive(Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Say {
    /// A friend asks the host for its time.
    Ask(Micros),
    Answer {
        asked: Micros,
        got: Micros,
        sent: Micros,
    },
    Songs(Vec<String>),
    /// How this song comes in after the one before it.
    Blend(usize, Blend),
    /// How far off a friend hears itself, in milliseconds; only `probe` says it.
    Off(f64),
    Now {
        song: usize,
        place: Place,
    },
}

#[derive(PartialEq, Debug)]
pub enum Heard {
    /// To the host: who came, or left.
    Came(u16),
    Left(u16),
    /// From this friend, or from the host as 0.
    Said(u16, Say),
}

pub struct Link {
    socket: WebSocket<Wire>,
    /// The room's code, for the host.
    pub code: Option<String>,
}

impl Link {
    pub fn open(http: &Http, url: &str) -> Result<Link> {
        Link::start(http, url, json!({ "open": true }))
    }

    pub fn join(http: &Http, url: &str, code: &str) -> Result<Link> {
        Link::start(http, url, json!({ "join": code }))
    }

    fn start(http: &Http, url: &str, hello: Value) -> Result<Link> {
        let mut wire = http.wire(url)?;
        wire.wait = PATIENCE;
        let config = WebSocketConfig::default()
            .read_buffer_size(4 << 10)
            .write_buffer_size(0)
            .max_message_size(Some(LONGEST))
            .max_frame_size(Some(LONGEST));
        let (mut socket, _) = tungstenite::client::client_with_config(url, wire, Some(config))
            .map_err(|_| Error::Net("the room's server did not answer as one".into()))?;
        socket.send(Message::text(hello.to_string())).map_err(gone)?;
        let answer = loop {
            if let Message::Text(t) = socket.read().map_err(gone)? {
                break serde_json::from_str::<Value>(&t).map_err(|_| Error::Parse("not JSON"))?;
            }
        };
        if let Some(why) = answer["no"].as_str() {
            return Err(Error::Refused(
                match why {
                    "code" => "No room has this code. Ask for a new invite.",
                    "full" => "This room is full.",
                    "wait" => "Too many wrong codes. Try again in a minute.",
                    _ => "The room did not let this app in.",
                }
                .into(),
            ));
        }
        Ok(Link { socket, code: answer["code"].as_str().map(String::from) })
    }

    /// The host says `to` a friend, or to all with 0; a friend always speaks to the host.
    pub fn say(&mut self, to: u16, what: &Say) -> Result<()> {
        let mut bytes = if self.code.is_some() { to.to_be_bytes().to_vec() } else { vec![] };
        serde_json::to_writer(&mut bytes, what).expect("it is plain data");
        self.socket.send(Message::binary(bytes)).map_err(gone)
    }

    /// What came within `wait`. Something that makes no sense is left out.
    pub fn listen(&mut self, wait: Duration) -> Result<Option<Heard>> {
        self.socket.get_mut().wait = wait;
        let got = self.socket.read();
        self.socket.get_mut().wait = PATIENCE;
        match got {
            Ok(m) => Ok(self.read(&m)),
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(gone(e)),
        }
    }

    fn read(&self, m: &Message) -> Option<Heard> {
        match m {
            Message::Text(t) => {
                let v: Value = serde_json::from_str(t).ok()?;
                let number = |k: &str| v[k].as_u64().and_then(|n| u16::try_from(n).ok());
                number("came").map(Heard::Came).or(number("left").map(Heard::Left))
            }
            Message::Binary(b) if self.code.is_some() => {
                let (from, rest) = b.split_first_chunk::<2>()?;
                Some(Heard::Said(u16::from_be_bytes(*from), serde_json::from_slice(rest).ok()?))
            }
            Message::Binary(b) => Some(Heard::Said(0, serde_json::from_slice(b).ok()?)),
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
        let ask = Message::binary([&[0, 3][..], br#"{"ask":77}"#].concat());
        let nonsense = Message::binary(b"\0\x03{\"dance\":1}".to_vec());
        let (url, server) = server(r#"{"code":"K7P2MX"}"#, vec![Message::text(r#"{"came":3}"#), nonsense, ask]);
        let mut l = Link::open(&Http::new(None).unwrap(), &url).unwrap();
        assert_eq!(l.code.as_deref(), Some("K7P2MX"));
        assert_eq!(l.listen(Duration::from_millis(20)).unwrap(), None);
        let long = Duration::from_secs(5);
        assert_eq!(l.listen(long).unwrap(), Some(Heard::Came(3)));
        assert_eq!(l.listen(long).unwrap(), None);
        assert_eq!(l.listen(long).unwrap(), Some(Heard::Said(3, Say::Ask(77))));
        l.say(3, &Say::Ask(1)).unwrap();
        drop(l);
        let got = server.join().unwrap();
        assert_eq!(got[0], Message::text(r#"{"open":true}"#));
        assert_eq!(got[1], Message::binary([&[0, 3][..], br#"{"ask":1}"#].concat()));
    }

    #[test]
    fn a_wrong_code_says_so() {
        let (url, _server) = server(r#"{"no":"code"}"#, vec![]);
        let e = Link::join(&Http::new(None).unwrap(), &url, "AAAAAA").err().unwrap();
        assert_eq!(e.to_string(), "No room has this code. Ask for a new invite.");
    }

    #[test]
    fn a_broken_proxy_is_not_gone_around() {
        let (url, _server) = server(r#"{"code":"K7P2MX"}"#, vec![]);
        assert!(Link::open(&Http::new(Some("socks5://127.0.0.1:9")).unwrap(), &url).is_err());
    }
}
