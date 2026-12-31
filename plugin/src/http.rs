//! HTTP/1.1 heads, bodies and the rules for what may pass. The rules are those of the front door
//! (`tools/retail-tls/frontdoor/retail_proxy.py`, kit mode with the bearer login).

use crate::net::Wire;

pub const MAX_HEAD: usize = 64 * 1024;
const MAX_TARGET: usize = 8 * 1024;
const MAX_HEADERS: usize = 200;
pub const STREAMING_PATH: &str = "/simcity/streaming";

const MB: u64 = 1024 * 1024;

/// A refusal: the status for the game and a word for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refuse(pub u16, pub &'static str);

pub fn reason(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        414 => "URI Too Long",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "Status",
    }
}

/// Request or answer head. Text is Latin-1, as on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub method: String,
    pub target: String,
    pub status: u16,
    pub http10: bool,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    None,
    Length(u64),
    Chunked,
    Close,
}

fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl Head {
    fn lines(raw: &[u8], bad: Refuse) -> Result<(String, Vec<(String, String)>), Refuse> {
        let text: String = raw.strip_suffix(b"\r\n\r\n").ok_or(bad)?.iter().map(|b| *b as char).collect();
        let mut lines = text.split("\r\n");
        let first = lines.next().unwrap_or("").to_string();
        // Bytes above 0x7F are part of a text in another encoding and pass unchanged.
        let control = |c: char| c.is_ascii_control();
        if first.chars().any(control) {
            return Err(bad);
        }
        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':').ok_or(bad)?;
            // Also refuses folded lines and a space before the colon.
            if !is_token(name) || value.chars().any(|c| control(c) && c != '\t') || headers.len() >= MAX_HEADERS {
                return Err(bad);
            }
            headers.push((name.to_string(), value.trim_matches([' ', '\t']).to_string()));
        }
        Ok((first, headers))
    }

    pub fn request(raw: &[u8]) -> Result<Head, Refuse> {
        let bad = Refuse(400, "bad_request");
        let (first, headers) = Head::lines(raw, bad)?;
        let parts: Vec<&str> = first.split(' ').collect();
        let [method, target, version] = parts[..] else { return Err(bad) };
        if method.len() > 16 || !method.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(bad);
        }
        let http10 = match version {
            "HTTP/1.1" => false,
            "HTTP/1.0" => true,
            _ => return Err(Refuse(505, "http_version")),
        };
        if target.len() > MAX_TARGET {
            return Err(Refuse(414, "target_too_long"));
        }
        // The full form "https://host/path" is allowed by HTTP; only its path counts.
        let target = match target.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
                rest.find('/').map(|at| &rest[at..]).ok_or(bad)?
            }
            _ => target,
        };
        if !target.starts_with('/') || !target.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b'#') {
            return Err(bad);
        }
        Ok(Head { method: method.into(), target: target.into(), status: 0, http10, headers })
    }

    pub fn response(raw: &[u8]) -> Result<Head, Refuse> {
        let bad = Refuse(502, "bad_answer");
        let (first, headers) = Head::lines(raw, bad)?;
        let mut parts = first.splitn(3, ' ');
        let http10 = match parts.next() {
            Some("HTTP/1.1") => false,
            Some("HTTP/1.0") => true,
            _ => return Err(bad),
        };
        let code = parts.next().filter(|c| c.len() == 3).and_then(|c| c.parse().ok());
        let status = code.filter(|c| (100..600).contains(c)).ok_or(bad)?;
        Ok(Head { method: String::new(), target: String::new(), status, http10, headers })
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers.iter().filter(move |(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn has_word(&self, name: &str, word: &str) -> bool {
        self.all(name).flat_map(|v| v.split(',')).any(|v| v.trim().eq_ignore_ascii_case(word))
    }

    pub fn wants_websocket(&self) -> bool {
        self.has_word("upgrade", "websocket") && self.has_word("connection", "upgrade")
    }

    /// `None` when nothing is said about a body. Anything two readers could understand
    /// differently is refused (request smuggling).
    fn declared(&self, bad: Refuse) -> Result<Option<Framing>, Refuse> {
        let coding: Vec<&str> = self.all("transfer-encoding").collect();
        let lengths: Vec<&str> = self.all("content-length").collect();
        if !coding.is_empty() {
            if !lengths.is_empty() || self.http10 || coding.len() != 1 || !coding[0].eq_ignore_ascii_case("chunked") {
                return Err(bad);
            }
            return Ok(Some(Framing::Chunked));
        }
        let Some(first) = lengths.first() else { return Ok(None) };
        let digits = !first.is_empty() && first.len() <= 15 && first.bytes().all(|b| b.is_ascii_digit());
        if !digits || lengths.iter().any(|l| l != first) {
            return Err(bad);
        }
        Ok(Some(Framing::Length(first.parse().map_err(|_| bad)?)))
    }

    pub fn request_framing(&self) -> Result<Framing, Refuse> {
        Ok(match self.declared(Refuse(400, "bad_framing"))? {
            None | Some(Framing::Length(0)) => Framing::None,
            Some(framing) => framing,
        })
    }

    pub fn response_framing(&self, method: &str) -> Result<Framing, Refuse> {
        let declared = self.declared(Refuse(502, "bad_answer_framing"))?;
        if method == "HEAD" || self.status < 200 || self.status == 204 || self.status == 304 {
            return Ok(Framing::None);
        }
        Ok(declared.unwrap_or(Framing::Close))
    }
}

/// The path as the rules see it: decoded once, `\` as `/`, no empty or dot parts, lower case.
pub fn normalize(target: &str) -> String {
    let raw = target.split('?').next().unwrap_or("").as_bytes();
    let mut path = Vec::with_capacity(raw.len());
    let mut at = 0;
    while at < raw.len() {
        let hex = |i: usize| raw.get(i).and_then(|b| (*b as char).to_digit(16));
        match (raw[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                path.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, _, _) => {
                path.push(byte);
                at += 1;
            }
        }
    }
    let path = String::from_utf8_lossy(&path).replace('\\', "/").to_lowercase();
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Paths the server could read differently from `normalize`: encoded dots and separators,
/// dot parts, backslashes, control characters. The game sends none of these.
pub fn is_ambiguous(target: &str) -> bool {
    let path = target.split('?').next().unwrap_or("").to_ascii_lowercase();
    ["%2e", "%2f", "%5c", "%25", "%3f", "\\"].iter().any(|bad| path.contains(bad))
        || path.split('/').any(|part| part == "." || part == "..")
        || normalize(&path).chars().any(char::is_control)
}

/// First part of every path the game asks for, without `/simcity[/rest]`. The server's own pages
/// (`/openscp/`, `/admin`, `/auth`) are not among them.
const GAME_PATHS: &[&str] = &[
    "avatar", "box", "challengeservice", "citylog", "configuration", "configuration.json",
    "filters.json", "invites", "launcher", "leaderboard", "leaderboards", "login.json", "logout",
    "logout.json", "market", "news.json", "nlogin.json", "parallelworlds.json", "region",
    "region.json", "regions", "serverdelta", "serverdeltas", "service_news.json", "settings.json",
    "streaming", "telemetryevent", "user", "user.json", "users", "verify",
];

fn without_prefix(path: &str) -> &str {
    ["/simcity/rest", "/simcity"]
        .iter()
        .find_map(|prefix| path.strip_prefix(prefix).filter(|rest| rest.starts_with('/')))
        .unwrap_or(path)
}

pub fn is_game_path(path: &str) -> bool {
    let rest = without_prefix(path);
    let parts: Vec<&str> = rest.split('/').skip(1).collect();
    let letters = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_lowercase());
    let language = |s: &str| {
        letters(s) || (s.len() == 5 && s.is_ascii() && letters(&s[..2]) && letters(&s[3..]) && b"-_".contains(&s.as_bytes()[2]))
    };
    parts.first().is_some_and(|first| GAME_PATHS.contains(first))
        || matches!(parts[..], [lang, "announcement.json"] if language(lang))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Json,
    BinaryRead,
    BinaryUpload,
    /// `PUT .../box/{n}/exit`: answered here, never passed on.
    Exit,
    WebSocket,
}

impl Route {
    pub fn is_binary(self) -> bool {
        matches!(self, Route::BinaryRead | Route::BinaryUpload)
    }

    pub fn request_cap(self) -> u64 {
        if self == Route::BinaryUpload { 128 * MB } else { 8 * MB }
    }

    pub fn response_cap(self) -> u64 {
        if self.is_binary() { 64 * MB } else { 8 * MB }
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// What a request is, and the path for the server when it differs (the server knows city data
/// only by its `/simcity/rest` names).
pub fn classify(method: &str, path: &str) -> (Route, Option<String>) {
    let read = matches!(method, "GET" | "HEAD");
    let upload = matches!(method, "POST" | "PUT" | "PATCH");
    let rest = without_prefix(path);
    let short = !path.starts_with("/simcity/rest/");
    let parts: Vec<&str> = rest.split('/').skip(1).collect();
    let binary = || match (read, upload) {
        (true, _) => Route::BinaryRead,
        (_, true) => Route::BinaryUpload,
        _ => Route::Json,
    };
    match parts[..] {
        ["serverdelta" | "serverdeltas", n] if read && is_number(n) => {
            (Route::BinaryRead, Some(format!("/simcity/rest/serverdelta/{n}")))
        }
        ["box", n, "exit"] if method == "PUT" && is_number(n) => (Route::Exit, None),
        ["box", n, "serverdelta" | "serverdeltas", "ids.json"] if read && is_number(n) => {
            (Route::BinaryRead, short.then(|| format!("/simcity/rest/box/{n}/serverdeltas/ids.json")))
        }
        ["box", n] | ["box", n, "state"] if is_number(n) => (binary(), None),
        ["box", n, "serverdelta" | "serverdeltas", m] if is_number(n) && is_number(m) => (binary(), None),
        ["box", n, "delta", m] | ["box", n, "delta", "session", m] if is_number(n) && is_number(m) => {
            (binary(), short.then(|| format!("/simcity/rest/box/{n}/delta/{m}")))
        }
        _ => (Route::Json, None),
    }
}

/// The number of the city in a path, and what follows it.
pub fn city_path(path: &str) -> Option<(u64, &str)> {
    let rest = without_prefix(path).strip_prefix("/box/")?;
    let (number, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let good = is_number(number) && number.len() <= 18 && !number.starts_with('0');
    Some((number.parse().ok().filter(|_| good)?, rest))
}

/// Our own address behind the button in the Options window.
pub fn save_window(path: &str) -> bool {
    without_prefix(path) == "/openscp-local/save"
}

/// Our own address behind the note on the screen.
pub fn notes(path: &str) -> bool {
    without_prefix(path) == "/openscp-local/notes"
}

/// Our own address behind the login button in the Options window.
pub fn login_window(path: &str) -> bool {
    without_prefix(path) == "/openscp-local/login"
}

const LOGIN_WORDS: [&str; 5] = ["login.json", "nlogin.json", "logout", "logout.json", "verify"];
/// Of the game's own headers only these go with such a request.
const LOGIN_HEADERS: &[&str] = &["origin", "user-agent", "accept", "accept-encoding", "accept-language", "x-build-id"];

/// The prefix and the word of a request about the game's own login, whatever follows them.
fn login_word(path: &str) -> Option<(&str, &'static str)> {
    let rest = without_prefix(path);
    let first = rest.split('/').nth(1)?;
    let word = LOGIN_WORDS.into_iter().find(|word| *word == first)?;
    Some((&path[..path.len() - rest.len()], word))
}

/// The address for the server of a request about the game's own login: always the same one. The server
/// wants a number after `verify` and does not use it.
pub fn login_target(path: &str) -> Option<String> {
    let (prefix, word) = login_word(path)?;
    Some(format!("{prefix}/{word}{}", if word == "verify" { "/1" } else { "" }))
}

/// Requests that start or end a game session carry the login only.
pub fn is_login_path(path: &str) -> bool {
    login_word(path).is_some_and(|(_, word)| word != "verify")
}

pub fn is_login_header(name: &str) -> bool {
    LOGIN_HEADERS.iter().any(|own| own.eq_ignore_ascii_case(name))
}

/// The target without `sessionid`: the game's own session means nothing to the server.
pub fn strip_session(target: &str) -> String {
    let Some((path, query)) = target.split_once('?') else { return target.to_string() };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let name = normalize(pair.split('=').next().unwrap_or(""));
            !pair.is_empty() && name.trim_start_matches('/').trim() != "sessionid"
        })
        .collect();
    if kept.is_empty() { path.to_string() } else { format!("{path}?{}", kept.join("&")) }
}

const HOP_BY_HOP: &[&str] = &[
    "connection", "keep-alive", "proxy-authenticate", "proxy-connection", "te", "trailer",
    "transfer-encoding", "upgrade", "content-length",
];
/// Set by this door, or claims a client could make about itself.
const CLIENT_DROP: &[&str] = &[
    "host", "expect", "cookie", "x-simcity-ajax-cookie", "authorization", "proxy-authorization",
    "sessionid", "cf-connecting-ip", "true-client-ip", "x-forwarded-for", "x-forwarded-host",
    "x-forwarded-proto", "x-real-ip", "forwarded", "x-openscp-local-states",
];

fn dropped(head: &Head, name: &str, more: &[&str]) -> bool {
    let name = name.to_ascii_lowercase();
    HOP_BY_HOP.contains(&name.as_str()) || more.contains(&name.as_str()) || head.has_word("connection", &name)
}

pub fn client_headers(head: &Head) -> impl Iterator<Item = &(String, String)> {
    head.headers.iter().filter(move |(name, _)| {
        !dropped(head, name, CLIENT_DROP) && !name.to_ascii_lowercase().starts_with("cf-access-")
    })
}

pub fn server_headers(head: &Head) -> impl Iterator<Item = &(String, String)> {
    head.headers.iter().filter(move |(name, value)| {
        !dropped(head, name, &[])
            && !crate::states::is_control_header(name)
            && !(name.eq_ignore_ascii_case("set-cookie") && value.to_ascii_lowercase().starts_with("cf_"))
    })
}

/// The game's own pages say `game://`; every other `Origin` is a web page and is refused.
pub fn check_origin(head: &Head) -> Result<(), Refuse> {
    match head.all("origin").all(|o| o.to_ascii_lowercase().starts_with("game://")) {
        true => Ok(()),
        false => Err(Refuse(403, "web_page")),
    }
}

/// Reads one body off a connection, never past its end and never more than `cap`.
pub struct Body {
    framing: Framing,
    left: u64,
    cap: u64,
    pub total: u64,
    first_chunk: bool,
    bad: Refuse,
}

impl Body {
    pub fn new(framing: Framing, cap: u64, too_big: Refuse, bad: Refuse) -> Result<Body, Refuse> {
        let left = if let Framing::Length(n) = framing { n } else { 0 };
        if left > cap {
            return Err(too_big);
        }
        Ok(Body { framing, left, cap, total: 0, first_chunk: true, bad })
    }

    /// The next bytes; 0 at the end.
    pub fn read(&mut self, wire: &mut Wire, out: &mut [u8]) -> Result<usize, Refuse> {
        let bad = self.bad;
        match self.framing {
            Framing::None => return Ok(0),
            Framing::Length(_) if self.left == 0 => return Ok(0),
            Framing::Chunked if self.left == 0 => {
                if !self.first_chunk && wire.read_line(2).map_err(|_| bad)? != "" {
                    return Err(bad);
                }
                self.first_chunk = false;
                let line = wire.read_line(256).map_err(|_| bad)?;
                let size = line.split(';').next().unwrap_or("").trim_end_matches([' ', '\t']);
                if size.is_empty() || size.len() > 8 || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad);
                }
                self.left = u64::from_str_radix(size, 16).map_err(|_| bad)?;
                if self.left == 0 {
                    for _ in 0..32 {
                        if wire.read_line(8192).map_err(|_| bad)?.is_empty() {
                            self.framing = Framing::None;
                            return Ok(0);
                        }
                    }
                    return Err(bad);
                }
            }
            _ => {}
        }
        let want = if self.framing == Framing::Close { out.len() } else { out.len().min(self.left.min(1 << 30) as usize) };
        let got = wire.read_some(&mut out[..want]).map_err(|_| bad)?;
        if got == 0 {
            return if self.framing == Framing::Close { Ok(0) } else { Err(bad) };
        }
        self.left = self.left.saturating_sub(got as u64);
        self.total += got as u64;
        if self.total > self.cap { Err(bad) } else { Ok(got) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(text: &str) -> Result<Head, Refuse> {
        Head::request(text.as_bytes())
    }

    #[test]
    fn request_heads() {
        let head = req("GET /a?b HTTP/1.1\r\nHost: x\r\nX-Y:  z \r\n\r\n").unwrap();
        assert_eq!((head.target.as_str(), head.get("x-y")), ("/a?b", Some("z")));
        assert_eq!(req("GET https://127.0.0.1/a HTTP/1.0\r\n\r\n").unwrap().target, "/a");
        for bad in ["GET /a HTTP/1.1\r\n", "GET  /a HTTP/1.1\r\n\r\n", "get /a HTTP/1.1\r\n\r\n",
                    "GET a HTTP/1.1\r\n\r\n", "GET /a HTTP/1.1\r\n folded: x\r\n\r\n",
                    "GET /a HTTP/1.1\r\nA : x\r\n\r\n", "GET /a HTTP/1.1\r\nA: x\ny\r\n\r\n",
                    "GET /a HTTP/1.1\r\nnocolon\r\n\r\n", "GET /a HTTP/2\r\n\r\n", "\r\n\r\n"] {
            assert!(req(bad).is_err(), "{bad:?}");
        }
        assert_eq!(req(&format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(9000))).unwrap_err().0, 414);
    }

    #[test]
    fn framing_that_could_be_read_two_ways_is_refused() {
        let framing = |headers: &str| req(&format!("POST /a HTTP/1.1\r\n{headers}\r\n")).unwrap().request_framing();
        assert_eq!(framing(""), Ok(Framing::None));
        assert_eq!(framing("Content-Length: 5\r\n"), Ok(Framing::Length(5)));
        assert_eq!(framing("Transfer-Encoding: chunked\r\n"), Ok(Framing::Chunked));
        for bad in ["Content-Length: 5\r\nTransfer-Encoding: chunked\r\n", "Content-Length: 5\r\nContent-Length: 6\r\n",
                    "Content-Length: +5\r\n", "Content-Length: 5, 5\r\n", "Transfer-Encoding: gzip, chunked\r\n",
                    "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n", "Content-Length: \r\n"] {
            assert!(framing(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_game_paths() {
        for good in ["/login.json", "/simcity/rest/box/1/state", "/simcity/streaming", "/en-us/announcement.json", "/SimCity/Regions"] {
            assert!(is_game_path(&normalize(good)), "{good}");
        }
        for bad in ["/", "/openscp/v1/auth/token", "/admin", "/box/../admin", "/box/%2e%2e/admin", "/simcity", "/health/ready",
                    "/simcity/rest/openscp/v1/info", "/box/..%2fadmin", "/é"] {
            assert!(!is_game_path(&normalize(bad)), "{bad}");
        }
        for bad in ["/box/%2e%2e/admin", "/admin/../box/1", "/box\\1", "/box/%252e%252e/admin", "/box/%252e./x", "/nlogin.json/%2E./x",
                    "/nlogin.json%0A", "/nlogin%0d.json", "/%00verify/1", "/verify/1%7f", "/verify/%250A", "/nlogin.json/..\\x", "/box/1%3F/../x", "/nlogin.json%3fa=1"] {
            assert!(is_ambiguous(bad), "{bad}");
        }
        assert!(!is_ambiguous("/simcity/rest/box/1/state?x=%2e"));
    }

    #[test]
    fn routes() {
        let is = |m: &str, p: &str| classify(m, p);
        assert_eq!(is("GET", "/box/7/state"), (Route::BinaryRead, None));
        assert_eq!(is("PUT", "/simcity/rest/box/7/state"), (Route::BinaryUpload, None));
        assert_eq!(is("PUT", "/box/7/exit"), (Route::Exit, None));
        assert_eq!(is("GET", "/box/7/delta/session/9"), (Route::BinaryRead, Some("/simcity/rest/box/7/delta/9".into())));
        assert_eq!(is("GET", "/simcity/rest/box/7/delta/9"), (Route::BinaryRead, None));
        assert_eq!(is("GET", "/serverdeltas/9"), (Route::BinaryRead, Some("/simcity/rest/serverdelta/9".into())));
        assert_eq!(is("GET", "/simcity/box/7/serverdelta/ids.json"), (Route::BinaryRead, Some("/simcity/rest/box/7/serverdeltas/ids.json".into())));
        assert_eq!(is("GET", "/box/7/region.json"), (Route::Json, None));
        assert_eq!(is("DELETE", "/box/7"), (Route::Json, None));
    }

    #[test]
    fn the_games_own_login_has_one_address() {
        for (asked, sent) in [
            ("/simcity/rest/nlogin.json?a=1", Some("/simcity/rest/nlogin.json")), ("/NLogin.json/abc/d", Some("/nlogin.json")),
            ("/simcity/%6cogin.json", Some("/simcity/login.json")), ("//logout//x", Some("/logout")),
            ("/simcity/rest/verify/abc?b", Some("/simcity/rest/verify/1")), ("/Verify", Some("/verify/1")),
            ("/simcity/rest/user/nlogin.json", None), ("/nlogin.json;x", None), ("/verifyx/1", None), ("/box/1", None)] {
            assert_eq!(login_target(&normalize(asked)).as_deref(), sent, "{asked}");
        }
        assert!(is_login_path("/simcity/rest/logout.json/x") && !is_login_path("/verify/1"));
        assert!(is_login_header("Accept") && !is_login_header("Referer") && !is_login_header("Content-Type"));
    }

    #[test]
    fn session_is_removed() {
        assert_eq!(strip_session("/a?sessionID=1&b=2&&"), "/a?b=2");
        assert_eq!(strip_session("/a?session%69d=1"), "/a");
        assert_eq!(strip_session("/a"), "/a");
    }

    #[test]
    fn headers_are_filtered() {
        let head = req("GET /a HTTP/1.1\r\nHost: x\r\nAuthorization: secret\r\nCookie: a\r\nConnection: close, X-Hop\r\n\
                        X-Hop: 1\r\nCF-Access-Token: 1\r\nKeep: yes\r\n\r\n").unwrap();
        let names: Vec<&str> = client_headers(&head).map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Keep"]);
        assert!(check_origin(&head).is_ok());
        let page = req("GET /a HTTP/1.1\r\nOrigin: game://x\r\nOrigin: https://evil\r\n\r\n").unwrap();
        assert_eq!(check_origin(&page), Err(Refuse(403, "web_page")));
    }

    /// Random and damaged input must give an answer, never a panic.
    #[test]
    fn damaged_input_never_panics() {
        let seeds: [&[u8]; 3] = [
            b"PUT /simcity/rest/box/12/state?sessionid=%41 HTTP/1.1\r\nContent-Length: 5\r\nUpgrade: websocket\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nSet-Cookie: cf_x=1\r\n\r\n",
            b"GET /%e9%ff/%/..//announcement.json HTTP/1.1\r\nOrigin: game://\xff\r\n\r\n",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for round in 0..200_000 {
            let mut bytes = seeds[round % 3].to_vec();
            for _ in 0..next() % 6 {
                let at = next() % bytes.len();
                match next() % 3 {
                    0 => bytes[at] = next() as u8,
                    1 => {
                        bytes.remove(at);
                    }
                    _ => bytes.insert(at, b"\r\n %/:.\xff"[next() % 8]),
                }
            }
            if let Ok(head) = Head::request(&bytes) {
                let path = normalize(&head.target);
                let _ = (is_game_path(&path), classify(&head.method, &path), strip_session(&head.target),
                         is_ambiguous(&head.target), head.request_framing(), client_headers(&head).count(),
                         crate::log::mask(&head.target), is_login_path(&path));
            }
            if let Ok(head) = Head::response(&bytes) {
                let _ = (head.response_framing("GET"), server_headers(&head).count());
            }
        }
    }
}
