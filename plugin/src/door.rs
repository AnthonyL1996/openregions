//! The door the game talks to: checks each request, adds the login and passes it on.

use crate::city_file::hex;
use crate::config::Config;
use crate::http::{self, Body, Framing, Head, Refuse, Route};
use crate::log;
use crate::login::{LOGIN_CHANGES, Login, NO_LOGIN, Refused, State, refused};
use crate::names::{self, Names};
use crate::net::{Conn, Pieces, Wire};
use crate::relay;
use crate::saver::{Event, Saver};
use crate::states::{self, States};
use crate::upstream::{Upstream, read_answer};
use serde_json::{Value, json};
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

/// An upload or download may take this long in all; each wait inside it is 30 seconds at most.
const WHOLE: Duration = Duration::from_secs(600);
const ASK: Duration = Duration::from_secs(30);
const ATTEMPTS: usize = 3;

pub struct Door {
    pub config: Config,
    pub upstream: Arc<Upstream>,
    pub login: Arc<Login>,
    /// First states from the player's own game; `None` when that cannot be read.
    pub states: Option<States>,
    /// Hears what the game does with its cities.
    pub saver: Saver,
    pub names: Names,
}

/// Login headers for one try, and what is used in them.
struct Keys {
    token: String,
    session: Option<String>,
}

impl Door {
    /// What a request needs. Without a login the browser opens after a while, unless the start window has our button.
    fn keys(&self, with_session: bool, old: Option<(&Keys, Refused)>) -> Result<Keys, Refuse> {
        let number = self.login.who().1;
        let keys = self.find_keys(with_session, old);
        match &keys {
            Err(NO_LOGIN) => {
                self.login.refused(number);
                self.login.wait_for_window(|| self.upstream.stop.stopped());
            }
            Err(_) => {}
            Ok(_) => self.login.accepted(),
        }
        keys
    }

    fn find_keys(&self, with_session: bool, old: Option<(&Keys, Refused)>) -> Result<Keys, Refuse> {
        let (bad_token, bad_session) = match &old {
            Some((keys, Refused::Token)) => (Some(keys.token.as_str()), None),
            Some((keys, Refused::Session)) => (None, keys.session.as_deref()),
            None => (None, None),
        };
        for _ in 0..3 {
            let number = self.login.who().1;
            let session = if with_session { Some(self.login.session(bad_session)?) } else { None };
            let token = self.login.token(bad_token)?;
            // The game keeps who plays until it ends: nothing of it may go to the server as somebody else's.
            let other = if with_session { self.login.not_the_first() } else { self.login.ask_other_player() };
            if self.login.who().1 != number || other == Err(LOGIN_CHANGES) {
                continue; // these can be of two logins
            }
            return if other? { Err(Refuse(403, "other_player")) } else { Ok(Keys { token, session }) };
        }
        Err(LOGIN_CHANGES)
    }

    pub fn handle(&self, wire: &mut Wire) {
        let (label, result) = match wire.read_head(http::MAX_HEAD) {
            Ok(raw) => match Head::request(&raw) {
                Ok(head) => {
                    let known = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
                    let method = known.into_iter().find(|known| *known == head.method).unwrap_or("?");
                    let label = format!("{method} {}", log::mask(&head.target));
                    let (binary, result) = self.request(wire, &head);
                    if let Err(refuse) = result {
                        answer(wire, refuse.0, binary);
                    }
                    (label, result)
                }
                Err(refuse) => {
                    answer(wire, refuse.0, false);
                    ("?".into(), Err(refuse))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                answer(wire, 431, false);
                ("?".into(), Err(Refuse(431, "head_too_long")))
            }
            Err(_) => return, // closed without a request
        };
        match result {
            Ok(status) => log::event("request", format_args!("{label} {status}{}", if wire.broken { " cut" } else { "" })),
            Err(Refuse(status, why)) => log::event("refused", format_args!("{label} {status} {why}")),
        }
    }

    /// Whether errors of this route have no body, and the status or refusal. After `Ok` the
    /// answer is sent; after `Err` nothing was sent yet.
    fn request(&self, wire: &mut Wire, head: &Head) -> (bool, Result<u16, Refuse>) {
        let path = http::normalize(&head.target);
        let (mut route, rewritten) = http::classify(&head.method, &path);
        let binary = route.is_binary();
        if let Err(refuse) = http::check_origin(head) {
            return (binary, Err(refuse));
        }
        if http::save_window(&path) {
            return (false, self.save_window(wire, head));
        }
        if http::notes(&path) {
            return (false, self.notes(wire, head));
        }
        if http::login_window(&path) {
            return (false, self.login_window(wire, head));
        }
        if let Some((box_id, name)) = names::asked(&head.method, &head.target) {
            return (false, self.new_name(wire, head, box_id, &name));
        }
        if http::is_ambiguous(&head.target) || !http::is_game_path(&path) {
            return (binary, Err(Refuse(404, "not_a_game_path")));
        }
        if path == http::STREAMING_PATH && head.wants_websocket() {
            route = Route::WebSocket;
        }
        let result = match route {
            Route::Exit => self.exit(wire, head, &path),
            Route::WebSocket => self.live(wire, head),
            _ => self.pass(wire, head, route, &path, rewritten),
        };
        (binary, result)
    }

    /// Leaving a city: the server keeps no visits, so the game gets its "yes" here.
    /// While a save of the city runs the answer waits, because the city is gone soon after it.
    fn exit(&self, wire: &mut Wire, head: &Head, path: &str) -> Result<u16, Refuse> {
        if head.request_framing()? != Framing::None {
            return Err(Refuse(400, "exit_body"));
        }
        if let Some((box_id, _)) = http::city_path(path) {
            self.saver.leaving(box_id);
        }
        send_json(wire, 200, r#"{"resultCode":0,"success":true}"#);
        Ok(200)
    }

    /// A new name for a city. The game sends it once, so it is kept when the server does not get it.
    fn new_name(&self, wire: &mut Wire, head: &Head, box_id: u64, name: &str) -> Result<u16, Refuse> {
        let _turn = self.names.turn();
        let target = names::target(box_id, name);
        let result = self.pass(wire, head, Route::Json, &http::normalize(&target), Some(target));
        match result {
            Err(Refuse(_, "other_player")) => {} // not a name of the one who is logged in now
            // 401: a login that ended just now, and no change is asked twice. 403 and 404 can be of something in between;
            // the next try finds out.
            Ok(status) | Err(Refuse(status, _)) if status >= 500 || matches!(status, 401 | 403 | 404 | 408 | 429) => {
                self.names.missed(box_id, name, &self.login.player(), self.saver.name_of(box_id));
            }
            Ok(_) => self.names.answered(box_id, name),
            Err(_) => {} // a request that is not good, and nothing was sent
        }
        result
    }

    /// The "Save to server" button in the game's Options window (`mods/openscp-save-menu`). Never
    /// passed on. The game's web view names itself, so here a missing `Origin` is refused too.
    fn save_window(&self, wire: &mut Wire, head: &Head) -> Result<u16, Refuse> {
        let origin = own_page(head)?;
        let query = head.target.split_once('?').map_or("", |(_, query)| query);
        let doc = match (head.method.as_str(), query) {
            ("POST", "for=menu") => self.saver.window_ask(true),
            ("POST", "for=button") => self.saver.window_ask(false),
            ("GET", id) if id.len() == 19 && id.starts_with("id=") && id[3..].bytes().all(|b| b.is_ascii_hexdigit()) => {
                self.saver.window_state(&id[3..])
            }
            _ => return Err(Refuse(400, "bad_save_request")),
        };
        send_own(wire, origin, &doc);
        Ok(200)
    }

    /// What the same script shows on the screen: `Saver::notes`.
    fn notes(&self, wire: &mut Wire, head: &Head) -> Result<u16, Refuse> {
        let origin = own_page(head)?;
        if head.method != "GET" {
            return Err(Refuse(405, "notes_only_read"));
        }
        let mut doc = self.saver.notes();
        let word = match self.login.state() {
            State::Busy => Some("sign_in"),
            State::Out(_) => Some("signed_out"),
            State::In => self.login.other_player().then_some("other_start"),
        };
        if let (Some(word), Some(list)) = (word, doc["notes"].as_array_mut()) {
            list.retain(|note| note["what"] != "login"); // the same, without what to do
            list.insert(0, json!({"what": word, "box": 0, "city": ""}));
        }
        send_own(wire, origin, &doc);
        Ok(200)
    }

    /// The login button of the same script.
    fn login_window(&self, wire: &mut Wire, head: &Head) -> Result<u16, Refuse> {
        let origin = own_page(head)?;
        let query = head.target.split_once('?').map_or("", |(_, query)| query);
        send_own(wire, origin, &self.login_answer(&head.method, query)?);
        Ok(200)
    }

    /// For that button and for the start window (`page.rs`). Only `State`, a fixed word, the server's name and the player's
    /// own go to the page.
    pub fn login_answer(&self, method: &str, query: &str) -> Result<Value, Refuse> {
        let mut why = "";
        match (method, query) {
            ("GET", "") => {}
            ("GET", "for=start") => {
                why = self.login.trouble();
                if why.is_empty() && self.login.not_known() {
                    why = self.login.trouble(); // the login came while it asked
                    if why.is_empty() && self.login.not_known() {
                        why = "server_away";
                    }
                }
            }
            ("POST", "do=in") => self.login.sign_in_now(),
            // What is played in an open city could not be saved any more.
            ("POST", "do=out" | "do=out&city=none") => {
                let no = || self.saver.no_log_out(query.ends_with("none"));
                why = no().or_else(|| self.login.sign_out(no).err()).unwrap_or("");
            }
            _ => return Err(Refuse(400, "bad_login_request")),
        }
        let (state, last) = match self.login.state() {
            State::In => ("in", if self.login.other_player() { "other_player" } else { "" }),
            State::Busy => ("busy", ""),
            State::Out(last) => ("out", last),
        };
        Ok(json!({
            "state": state, "why": if why.is_empty() { last } else { why }, "server": self.config.server_name,
            "player": if state == "in" { self.login.player() } else { String::new() }}))
    }

    fn pass(&self, wire: &mut Wire, head: &Head, route: Route, path: &str, rewritten: Option<String>) -> Result<u16, Refuse> {
        let mut framing = head.request_framing()?;
        if route.is_binary() && framing == Framing::Chunked {
            return Err(Refuse(411, "length_needed"));
        }
        let mut body = Body::new(framing, route.request_cap(), Refuse(413, "too_big"), Refuse(400, "bad_body"))?;
        let mut target = http::strip_session(&head.target);
        // The game's own login says nothing to the server, which knows the player by ours: only that
        // the game asks is passed on.
        let bare = http::login_target(path);
        if let Some(bare) = &bare {
            target = bare.clone();
            if framing != Framing::None {
                go_on(wire, head)?;
                let mut part = vec![0_u8; 16 * 1024];
                while body.read(wire, &mut part)? > 0 {}
                framing = Framing::None;
            }
        }
        if let Some(path) = rewritten {
            target = match target.split_once('?') {
                Some((_, query)) => format!("{path}?{query}"),
                None => path,
            };
        }
        let city = City::of(&head.method, path);
        if let City::Load(box_id) = city {
            if !self.saver.may_load(box_id) {
                return Err(Refuse(503, "city_held"));
            }
            self.login.in_a_city();
        }
        wire.allow(WHOLE);
        let with_session = !http::is_login_path(path);
        let again = framing == Framing::None && matches!(head.method.as_str(), "GET" | "HEAD");
        let mut keys = self.keys(with_session, None)?;
        for attempt in 1.. {
            let up = &mut self.upstream.open(&self.config.server, WHOLE, Duration::ZERO)?;
            let lost = Refuse(502, "server_lost");
            up.conn.write_all(&latin1(&self.head_for_server(head, &target, framing, &keys, bare.is_some()))).map_err(|_| lost)?;
            if framing != Framing::None {
                go_on(wire, head)?;
            }
            // When the server stops listening it has usually answered already: read that.
            let _ = copy_up(wire, up, &mut body, framing)?;
            let reply = read_answer(up)?;
            if let Some(what) = refused(&reply) {
                // A new key for the next request too, also when this one cannot be repeated.
                let next = self.keys(with_session, Some((&keys, what)));
                if again && attempt < ATTEMPTS {
                    keys = next?;
                    continue;
                }
            }
            let mut sha = None;
            let status = self.answer_from(wire, up, &reply, head, route, &mut sha)?;
            self.tell_saver(city, status, sha, wire.broken);
            return Ok(status);
        }
        unreachable!("every pass of the loop returns or goes on")
    }

    /// The game got its whole answer to a request about a city.
    fn tell_saver(&self, city: City, status: u16, sha: Option<String>, broken: bool) {
        let (event, box_id) = match (city, sha) {
            (City::Shown(n), _) => (Event::Shown, n), // whatever the answer: the game asked
            _ if broken => return,
            (City::Enter(n), _) if status == 200 => (Event::Enter, n),
            (City::Load(n), Some(sha)) if status == 200 => (Event::Load(sha), n),
            (City::Play(n), _) if status / 100 == 2 => (Event::Play, n),
            _ => return,
        };
        self.saver.event(event, box_id);
    }

    fn head_for_server(&self, head: &Head, target: &str, framing: Framing, keys: &Keys, bare: bool) -> String {
        let mut out = format!("{} {target} HTTP/1.1\r\nHost: {}\r\n", head.method, self.config.server.authority());
        for (name, value) in http::client_headers(head).filter(|(name, _)| !bare || http::is_login_header(name)) {
            out += &format!("{name}: {value}\r\n");
        }
        out += &format!("Authorization: Bearer {}\r\n", keys.token);
        if let Some(states) = &self.states {
            out += &format!("{}: {}\r\n", states::CAPABILITY, states.capability());
        }
        if let Some(session) = &keys.session {
            out += &format!("X-SimCity-Ajax-Cookie: sessionid={session}\r\n");
        }
        match framing {
            Framing::Length(n) => out += &format!("Content-Length: {n}\r\n"),
            Framing::Chunked => out += "Transfer-Encoding: chunked\r\n",
            _ if matches!(head.method.as_str(), "POST" | "PUT" | "PATCH") => out += "Content-Length: 0\r\n",
            _ => {}
        }
        out + "Connection: close\r\n\r\n"
    }

    fn answer_from(&self, wire: &mut Wire, up: &mut Wire, reply: &Head, head: &Head, route: Route,
                   sha: &mut Option<String>) -> Result<u16, Refuse> {
        let bad = Refuse(502, "bad_answer");
        if reply.status == 101 {
            return Err(bad);
        }
        if matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            let place = reply.get("location").unwrap_or("");
            let own = place.starts_with('/') && !place.starts_with("//") && !place.starts_with("/\\");
            if !own || !http::is_game_path(&http::normalize(place)) {
                return Err(Refuse(502, "sent_elsewhere"));
            }
        }
        let path = head.target.split('?').next().unwrap_or("");
        let first = self.states.as_ref().filter(|_| matches!(head.method.as_str(), "GET" | "HEAD"));
        if let Some(state) = first.and_then(|states| states.answer(path, reply)) {
            *sha = Some(String::new()); // from nothing that the server has
            return Ok(send_state(wire, &state, head.method == "HEAD"));
        }
        if route.is_binary() && reply.status >= 400 {
            let mut out = format!("HTTP/1.1 {} {}\r\n", reply.status, http::reason(reply.status));
            for (name, value) in http::server_headers(reply) {
                if !["content-type", "content-encoding"].contains(&name.to_ascii_lowercase().as_str()) {
                    out += &format!("{name}: {value}\r\n");
                }
            }
            let _ = wire.conn.write_all(&latin1(&(out + "Content-Length: 0\r\nConnection: close\r\n\r\n")));
            return Ok(reply.status);
        }
        let framing = reply.response_framing(&head.method)?;
        if route.is_binary() && matches!(framing, Framing::Chunked | Framing::Close) {
            return Err(Refuse(502, "length_missing"));
        }
        let mut body = Body::new(framing, route.response_cap(), Refuse(502, "answer_too_big"), bad)?;
        let mut out = format!("HTTP/1.1 {} {}\r\n", reply.status, http::reason(reply.status));
        for (name, value) in http::server_headers(reply) {
            out += &format!("{name}: {value}\r\n");
        }
        let mut whole = None;
        match framing {
            Framing::Length(n) => out += &format!("Content-Length: {n}\r\n"),
            Framing::None => {
                // A HEAD answer may name the size it would have had.
                let size = reply.get("content-length").filter(|_| head.method == "HEAD");
                if let Some(size) = size {
                    out += &format!("Content-Length: {size}\r\n");
                } else if reply.status != 204 && reply.status != 304 {
                    out += "Content-Length: 0\r\n";
                }
            }
            // Small text answers: read them whole, so that a broken one becomes an error and
            // never a shortened answer.
            Framing::Chunked | Framing::Close => {
                let (mut data, mut part) = (Pieces::default(), vec![0_u8; 16 * 1024]);
                loop {
                    match body.read(up, &mut part)? {
                        0 => break,
                        n if data.push(&part[..n]) => {}
                        _ => return Err(Refuse(502, "no_memory")),
                    }
                }
                out += &format!("Content-Length: {}\r\n", data.len());
                whole = Some(data);
            }
        }
        out += "Connection: close\r\n\r\n";
        // From here the answer has begun: a failure can only cut the connection.
        wire.broken = true;
        let mut send = |data: &[u8]| wire.conn.write_all(data).is_ok();
        if !send(&latin1(&out)) {
            return Ok(reply.status);
        }
        if let Some(mut data) = whole {
            while !data.is_empty() {
                if !send(data.front()) {
                    return Ok(reply.status);
                }
                data.advance(data.front().len());
            }
            wire.broken = false;
            return Ok(reply.status);
        }
        let mut part = vec![0_u8; 64 * 1024];
        let mut hash = openssl::sha::Sha256::new();
        loop {
            match body.read(up, &mut part) {
                Ok(0) => {
                    wire.broken = false;
                    let founding = reply.get("x-openscp-founding-seed").is_some();
                    *sha = Some(if founding { String::new() } else { hex(&hash.finish()) });
                    break;
                }
                Ok(n) if send(&part[..n]) => hash.update(&part[..n]),
                Ok(_) => break,
                Err(why) => {
                    log::event("answer_cut", why.1);
                    break;
                }
            }
        }
        Ok(reply.status)
    }

    /// The live connection of a region.
    fn live(&self, wire: &mut Wire, head: &Head) -> Result<u16, Refuse> {
        if head.method != "GET" || head.request_framing()? != Framing::None {
            return Err(Refuse(400, "bad_upgrade"));
        }
        let (server, path) = self.login.live_address()?;
        let query = http::strip_session(&head.target).split_once('?').map(|(_, q)| format!("?{q}")).unwrap_or_default();
        let login = self.login.who().1; // before the keys: a change in between ends it too
        let mut keys = self.keys(true, None)?;
        for attempt in 1..=2 {
            let up = &mut self.upstream.open(&server, ASK, Duration::ZERO)?;
            let mut ask = format!("GET {path}{query} HTTP/1.1\r\nHost: {}\r\n", server.authority());
            for (name, value) in http::client_headers(head) {
                ask += &format!("{name}: {value}\r\n");
            }
            ask += &format!("Authorization: Bearer {}\r\n", keys.token);
            if let Some(session) = &keys.session {
                ask += &format!("Cookie: sessionid={session}\r\n");
            }
            ask += "Upgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
            up.conn.write_all(&latin1(&ask)).map_err(|_| Refuse(502, "server_lost"))?;
            let reply = read_answer(up)?;
            if let Some(what) = refused(&reply) {
                keys = self.keys(true, Some((&keys, what)))?;
                if attempt == 1 {
                    continue;
                }
            }
            if reply.status != 101 {
                // A redirect would make no sense to the game's socket.
                let status = if (300..400).contains(&reply.status) { 502 } else { reply.status };
                answer(wire, status, true);
                return Ok(status);
            }
            let mut out = String::from("HTTP/1.1 101 Switching Protocols\r\n");
            for (name, value) in http::server_headers(&reply) {
                out += &format!("{name}: {value}\r\n");
            }
            out += "Upgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
            if wire.conn.write_all(&latin1(&out)).is_err() {
                return Ok(101);
            }
            log::event("live_open", "");
            let (to_game, to_server) = (up.take_buffered(), wire.take_buffered());
            let (sent, got, why) = relay::run(&mut wire.conn, &mut up.conn, to_server, to_game,
                                              || self.login.who().1 != login);
            log::event("live_closed", format_args!("{why} to_server={sent} to_game={got}"));
            return Ok(101);
        }
        Err(Refuse(503, "login_needed"))
    }
}

/// What a request says about a city.
#[derive(Clone, Copy)]
enum City {
    No,
    Enter(u64),
    Load(u64),
    Shown(u64),
    Play(u64),
}

impl City {
    fn of(method: &str, path: &str) -> City {
        let Some((n, rest)) = http::city_path(path) else { return City::No };
        match (method, rest) {
            ("GET", "") => City::Load(n),
            ("GET", "/region.json") => City::Enter(n),
            ("GET", rest) if rest.eq_ignore_ascii_case("/metadata/timelinePopulationData.json") => City::Shown(n),
            ("PUT", rest) if rest.starts_with("/delta/") || rest.starts_with("/state/") => City::Play(n),
            _ => City::No,
        }
    }
}

fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

/// Copy the request body. `Err`: the client's fault. `Ok(false)`: the server took no more.
fn copy_up(wire: &mut Wire, up: &mut Wire, body: &mut Body, framing: Framing) -> Result<bool, Refuse> {
    let mut part = vec![0_u8; if framing == Framing::None { 0 } else { 64 * 1024 }];
    while framing != Framing::None {
        let n = body.read(wire, &mut part)?;
        let sent = match (framing, n) {
            (Framing::Chunked, 0) => up.conn.write_all(b"0\r\n\r\n"),
            (_, 0) => return Ok(true),
            (Framing::Chunked, n) => {
                let head = format!("{n:x}\r\n");
                up.conn.write_all(head.as_bytes()).and_then(|()| up.conn.write_all(&part[..n])).and_then(|()| up.conn.write_all(b"\r\n"))
            }
            (_, n) => up.conn.write_all(&part[..n]),
        };
        if sent.is_err() {
            return Ok(false);
        }
        if n == 0 {
            break;
        }
    }
    Ok(true)
}

/// A first state as the server sends a saved one. 200, in the log with the line of `states`.
fn send_state(wire: &mut Wire, state: &[u8], head_only: bool) -> u16 {
    let md5 = openssl::hash::hash(openssl::hash::MessageDigest::md5(), state).map(|d| hex(&d)).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/simcity-box\r\nContent-MD5: {md5}\r\nETag: \"{}\"\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        hex(&openssl::sha::sha256(state)),
        state.len()
    );
    let sent = wire.conn.write_all(head.as_bytes()).and_then(|()| wire.conn.write_all(if head_only { &[] } else { state }));
    wire.broken = sent.is_err();
    200
}

/// The page of the game that asks, for an address of our own. Without a body.
fn own_page(head: &Head) -> Result<&str, Refuse> {
    let origins: Vec<&str> = head.all("origin").collect();
    let [origin] = origins[..] else { return Err(Refuse(403, "web_page")) };
    match head.request_framing()? {
        Framing::None => Ok(origin),
        _ => Err(Refuse(400, "save_request_body")),
    }
}

fn send_own(wire: &mut Wire, origin: &str, doc: &serde_json::Value) {
    let more = format!("Access-Control-Allow-Origin: {origin}\r\nCache-Control: no-store\r\n");
    send_json_with(wire, 200, &doc.to_string(), &more);
}

/// A game that asks first gets the word to send its body.
fn go_on(wire: &mut Wire, head: &Head) -> Result<(), Refuse> {
    if head.get("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
        wire.conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").map_err(|_| Refuse(400, "client_gone"))?;
    }
    Ok(())
}

fn send_json(wire: &mut Wire, status: u16, body: &str) {
    send_json_with(wire, status, body, "");
}

fn send_json_with(wire: &mut Wire, status: u16, body: &str, more: &str) {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        http::reason(status),
        body.len()
    );
    let _ = wire.conn.write_all(head.as_bytes());
}

/// An error answer. The game reads the body of a city data answer as a city: those have none.
fn answer(wire: &mut Wire, status: u16, empty: bool) {
    if empty {
        let head = format!("HTTP/1.1 {status} {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", http::reason(status));
        let _ = wire.conn.write_all(head.as_bytes());
    } else {
        send_json(wire, status, &format!("{{\"resultCode\":{status}}}"));
    }
}

/// Serve one connection of the game: one request, or one live connection.
pub fn serve(door: &Door, conn: Conn) {
    let mut wire = Wire::new(conn);
    wire.allow(ASK);
    door.handle(&mut wire);
    wire.finish();
}
