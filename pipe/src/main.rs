//! The pipe of "Listen with friends". Everybody connects outwards to it: one app opens a room, others join it
//! by its code, and bytes go between the host and each friend. What they say it does not read or keep.
//!
//! Text messages are for the pipe itself, binary ones are passed on:
//! - first `{"open":true}` or `{"join":"K7P2MX"}`; the answer is `{"code":…}`, `{"in":true}` or `{"no":why}`
//! - the host hears `{"came":n}` and `{"left":n}`
//! - friend to host: the host gets the friend's number (2 bytes, big end first) before the bytes
//! - host to friends: the number of one, or 0 for all, before the bytes; they get the bytes alone

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc::{Receiver, Sender, channel},
    time::{interval, timeout},
};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Request, Response},
    protocol::WebSocketConfig,
};

/// 0 to 9 and the letters without I, L and O.
const LETTERS: &[u8; 33] = b"0123456789ABCDEFGHJKMNPQRSTUVWXYZ";
const CODE: usize = 6;

#[derive(Clone, Copy)]
struct Limits {
    people: usize,
    in_room: usize,
    message: usize,
    /// Messages a second, and how many may come at once.
    pace: (f64, f64),
    /// From one address in a minute.
    wrong_codes: usize,
    hello: Duration,
    silent: Duration,
}

const LIMITS: Limits = Limits {
    people: 5000,
    in_room: 20,
    message: 64 << 10,
    pace: (5.0, 20.0),
    wrong_codes: 10,
    hello: Duration::from_secs(10),
    silent: Duration::from_secs(75),
};

struct Room {
    host: Sender<Message>,
    friends: HashMap<u16, Sender<Message>>,
    last: u16,
}

#[derive(Default)]
struct All {
    people: usize,
    rooms: HashMap<String, Room>,
    wrong: HashMap<IpAddr, Vec<Instant>>,
}

type Shared = Arc<Mutex<All>>;

/// What somebody is in a room.
struct Seat {
    code: String,
    /// 0 is the host.
    number: u16,
}

fn code() -> String {
    let mut s = String::new();
    while s.len() < CODE {
        let mut b = [0u8];
        getrandom::fill(&mut b).expect("the system's random numbers");
        // Above the last whole round some letters would come more often.
        if b[0] < 231 {
            s.push(LETTERS[b[0] as usize % LETTERS.len()] as char);
        }
    }
    s
}

fn to_host(text: Value) -> Message {
    Message::text(text.to_string())
}

/// Gives a seat, or says why not.
fn sit(all: &Shared, limits: &Limits, from: IpAddr, hello: &str, me: &Sender<Message>) -> Result<Seat, &'static str> {
    let hello: Value = serde_json::from_str(hello).map_err(|_| "hello")?;
    let mut all = all.lock().unwrap();
    if hello["open"] == true {
        let code = loop {
            let c = code();
            if !all.rooms.contains_key(&c) {
                break c;
            }
        };
        all.rooms.insert(code.clone(), Room { host: me.clone(), friends: HashMap::new(), last: 0 });
        return Ok(Seat { code, number: 0 });
    }
    let wanted = hello["join"].as_str().ok_or("hello")?;
    all.wrong.retain(|_, w| {
        w.retain(|t| t.elapsed() < Duration::from_secs(60));
        !w.is_empty()
    });
    if all.wrong.get(&from).is_some_and(|w| w.len() >= limits.wrong_codes) {
        return Err("wait");
    }
    let Some(room) = all.rooms.get_mut(wanted) else {
        all.wrong.entry(from).or_default().push(Instant::now());
        return Err("code");
    };
    if room.friends.len() + 1 >= limits.in_room {
        return Err("full");
    }
    let number = room.last.checked_add(1).ok_or("full")?;
    room.last = number;
    room.host.try_send(to_host(json!({ "came": number }))).map_err(|_| "code")?;
    room.friends.insert(number, me.clone());
    Ok(Seat { code: wanted.into(), number })
}

/// Passes bytes on. Whoever does not take them in time is let go: `false` when that is the sender's host.
fn pass(all: &Shared, seat: &Seat, bytes: &[u8]) -> bool {
    let mut all = all.lock().unwrap();
    let Some(room) = all.rooms.get_mut(&seat.code) else { return false };
    if seat.number != 0 {
        let marked = [&seat.number.to_be_bytes(), bytes].concat();
        return room.host.try_send(Message::binary(marked)).is_ok();
    }
    let Some((to, bytes)) = bytes.split_first_chunk::<2>() else { return true };
    let (to, message) = (u16::from_be_bytes(*to), Message::binary(bytes.to_vec()));
    room.friends.retain(|n, f| (to != 0 && to != *n) || f.try_send(message.clone()).is_ok());
    true
}

/// shortcut: a room ends with its host's connection; step 2 of the plan hands it to the next friend.
fn leave(all: &Shared, seat: &Seat) {
    let mut all = all.lock().unwrap();
    if seat.number == 0 {
        all.rooms.remove(&seat.code);
    } else if let Some(room) = all.rooms.get_mut(&seat.code) {
        room.friends.remove(&seat.number);
        let _ = room.host.try_send(to_host(json!({ "left": seat.number })));
    }
}

/// nginx says whose connection it is; it is the only one that can reach this port.
fn real_address(request: &Request, socket: IpAddr) -> IpAddr {
    let told = request.headers().get("x-real-ip").and_then(|v| v.to_str().ok()?.parse().ok());
    told.filter(|_| socket.is_loopback()).unwrap_or(socket)
}

async fn talk(stream: TcpStream, from: SocketAddr, all: &Shared, limits: &Limits) -> Option<()> {
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .read_buffer_size(4 << 10)
        .write_buffer_size(0)
        .max_message_size(Some(limits.message))
        .max_frame_size(Some(limits.message));
    let mut address = from.ip();
    #[allow(clippy::result_large_err)] // the library's own type
    let look = |request: &Request, response: Response| {
        address = real_address(request, address);
        Ok(response)
    };
    let shaken = tokio_tungstenite::accept_hdr_async_with_config(stream, look, Some(config));
    let mut socket = timeout(limits.hello, shaken).await.ok()?.ok()?;
    let hello = timeout(limits.hello, socket.next()).await.ok()??.ok()?;
    let (me, mut inbox) = channel(32);
    let seat = match sit(all, limits, address, hello.to_text().ok()?, &me) {
        Ok(seat) => seat,
        Err(why) => {
            let _ = socket.send(to_host(json!({ "no": why }))).await;
            return None;
        }
    };
    // Only the room keeps a way in, so the inbox closes when the room lets go.
    drop(me);
    let welcome = if seat.number == 0 { json!({ "code": seat.code }) } else { json!({ "in": true }) };
    if socket.send(to_host(welcome)).await.is_ok() {
        converse(&mut socket, &mut inbox, &seat, all, limits).await;
    }
    leave(all, &seat);
    let _ = timeout(Duration::from_secs(2), socket.close(None)).await;
    None
}

async fn converse(
    socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>,
    inbox: &mut Receiver<Message>,
    seat: &Seat,
    all: &Shared,
    limits: &Limits,
) {
    let mut ping = interval(limits.silent / 3);
    let mut last = Instant::now();
    let (rate, burst) = limits.pace;
    let (mut may, mut counted) = (burst, Instant::now());
    loop {
        tokio::select! {
            out = inbox.recv() => match out {
                Some(m) => match timeout(limits.hello, socket.send(m)).await {
                    Ok(Ok(())) => {}
                    _ => return,
                },
                None => return,
            },
            _ = ping.tick() => {
                if last.elapsed() > limits.silent || socket.send(Message::Ping(Default::default())).await.is_err() {
                    return;
                }
            }
            got = socket.next() => {
                let Some(Ok(m)) = got else { return };
                last = Instant::now();
                // A host speaks to each friend.
                let each = match seat.number {
                    0 => all.lock().unwrap().rooms.get(&seat.code).map_or(1, |r| r.friends.len().max(1)) as f64,
                    _ => 1.0,
                };
                may = (may + counted.elapsed().as_secs_f64() * rate * each).min(burst * each) - 1.0;
                counted = Instant::now();
                if may < 0.0 {
                    return;
                }
                match m {
                    Message::Binary(b) if !pass(all, seat, &b) => return,
                    Message::Close(_) => return,
                    _ => {}
                }
            }
        }
    }
}

async fn serve(listener: TcpListener, all: Shared, limits: Limits) {
    loop {
        let Ok((stream, from)) = listener.accept().await else {
            // Out of file handles, most likely; they come back.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let all = all.clone();
        tokio::spawn(async move {
            let room_for_one = {
                let mut a = all.lock().unwrap();
                a.people += 1;
                a.people <= limits.people
            };
            if room_for_one {
                talk(stream, from, &all, &limits).await;
            }
            all.lock().unwrap().people -= 1;
        });
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let address = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:8770".into());
    match TcpListener::bind(&address).await {
        Ok(listener) => {
            println!("listening on {address}");
            serve(listener, Shared::default(), LIMITS).await;
        }
        Err(e) => {
            eprintln!("cannot listen on {address}: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

    type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn pipe(limits: Limits) -> (String, Shared) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, all) = (format!("ws://{}", l.local_addr().unwrap()), Shared::default());
        tokio::spawn(serve(l, all.clone(), limits));
        (url, all)
    }
    async fn say(url: &str, hello: Value) -> (Socket, Value) {
        let (mut s, _) = connect_async(url).await.unwrap();
        s.send(Message::text(hello.to_string())).await.unwrap();
        let v = text(&mut s).await;
        (s, v)
    }
    async fn next(s: &mut Socket) -> Option<Message> {
        loop {
            match timeout(Duration::from_secs(5), s.next()).await.expect("an answer in time") {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(m)) => return Some(m),
            }
        }
    }
    async fn text(s: &mut Socket) -> Value {
        serde_json::from_str(next(s).await.unwrap().to_text().unwrap()).unwrap()
    }
    async fn bytes(s: &mut Socket) -> Vec<u8> {
        next(s).await.unwrap().into_data().to_vec()
    }
    async fn open(url: &str) -> (Socket, String) {
        let (s, v) = say(url, json!({ "open": true })).await;
        (s, v["code"].as_str().unwrap().into())
    }

    #[tokio::test]
    async fn bytes_go_between_the_host_and_each_friend_only() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        assert!(code.len() == CODE && code.bytes().all(|b| LETTERS.contains(&b)));
        let (mut a, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "in": true }));
        assert_eq!(text(&mut host).await, json!({ "came": 1 }));
        let (mut b, _) = say(&url, json!({ "join": code })).await;
        assert_eq!(text(&mut host).await, json!({ "came": 2 }));

        a.send(Message::binary(b"hi".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut host).await, b"\0\x01hi");
        host.send(Message::binary(b"\0\x02to b".to_vec())).await.unwrap();
        host.send(Message::binary(b"\0\0to all".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut b).await, b"to b");
        assert_eq!(bytes(&mut b).await, b"to all");
        assert_eq!(bytes(&mut a).await, b"to all");

        drop(a);
        assert_eq!(text(&mut host).await, json!({ "left": 1 }));
        drop(host);
        assert!(next(&mut b).await.is_none());
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "code" }));
    }

    #[tokio::test]
    async fn guessing_codes_ends_after_some() {
        let (url, _) = pipe(LIMITS).await;
        let (_host, code) = open(&url).await;
        for _ in 0..LIMITS.wrong_codes {
            assert_eq!(say(&url, json!({ "join": "000000" })).await.1, json!({ "no": "code" }));
        }
        assert_eq!(say(&url, json!({ "join": code })).await.1, json!({ "no": "wait" }));
    }

    #[tokio::test]
    async fn a_full_room_and_a_full_pipe_refuse() {
        let (url, all) = pipe(Limits { in_room: 2, people: 3, ..LIMITS }).await;
        let (_host, code) = open(&url).await;
        let (_a, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "in": true }));
        let (b, v) = say(&url, json!({ "join": code })).await;
        assert_eq!(v, json!({ "no": "full" }));
        drop(b);
        while all.lock().unwrap().people > 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (_host2, _) = open(&url).await;
        assert!(connect_async(&url).await.is_err());
    }

    #[tokio::test]
    async fn too_much_and_too_fast_are_let_go() {
        let (url, _) = pipe(LIMITS).await;
        let (mut host, code) = open(&url).await;
        let (mut big, _) = say(&url, json!({ "join": code })).await;
        let _ = big.send(Message::binary(vec![0; LIMITS.message + 1])).await;
        assert!(next(&mut big).await.is_none());
        let (mut fast, _) = say(&url, json!({ "join": code })).await;
        for _ in 0..40 {
            let _ = fast.send(Message::binary(vec![1])).await;
        }
        assert!(next(&mut fast).await.is_none());
        // The room goes on.
        let (mut ok, _) = say(&url, json!({ "join": code })).await;
        host.send(Message::binary(b"\0\0on".to_vec())).await.unwrap();
        assert_eq!(bytes(&mut ok).await, b"on");
    }

    #[tokio::test]
    async fn who_says_nothing_is_let_go() {
        let quick = Limits { hello: Duration::from_millis(100), silent: Duration::from_millis(150), ..LIMITS };
        let (url, all) = pipe(quick).await;
        let (_mute, _) = connect_async(&url).await.unwrap();
        // It does not read, so it does not answer pings.
        let (_gone, _) = open(&url).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let all = all.lock().unwrap();
        assert_eq!((all.people, all.rooms.len()), (0, 0));
    }
}
