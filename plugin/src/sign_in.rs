//! The first login: Discord in the player's own browser. The server's side of it is described in
//! `server/crates/sc-login/README.md`, the launcher's in `retail-tls/frontdoor/openscp_login.py`.
//! Everything after it (store, renewal, game session) is in `store.rs` and `login.rs`.
//!
//! The code, the verifier, the state and the address with them never go to a log or a text.

use crate::config::Server;
use crate::http::{self, Head, Refuse};
use crate::log;
use crate::login::API;
use crate::net::{self, Conn, Stream, Wire};
use crate::store::{Tokens, now, tokens_from};
use crate::upstream::Upstream;
use openssl::sha::sha256;
use serde_json::json;
use std::io::Write as _;
use std::net::TcpStream;
use std::os::windows::io::AsRawSocket as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::POLLRDNORM;

/// The player has this long. The server gives up on its own pages at about the same time.
const WHOLE: Duration = Duration::from_secs(300);
/// Sending a request that has begun, and reading an answer.
const ASK: Duration = Duration::from_secs(3);
const REDEEM: Duration = Duration::from_secs(15);
const REDEEM_GRACE: Duration = Duration::from_secs(5);
/// Browsers open connections ahead and send nothing over them. They wait beside each other here.
const WAITING: usize = 16;

/// Where a first login comes from.
pub trait SignIn: Send + Sync {
    /// Log the player in at `server`. Called on a thread of its own, one at a time, never on the
    /// game's. It may take minutes, but has to look at `upstream.stop` ten times a second and
    /// return soon after a stop. The word in an `Err` goes to the log: a fixed word, never a value.
    fn sign_in(&self, server: &Server, upstream: &Upstream) -> Result<Tokens, Refuse>;

    /// The player asks again while `sign_in` waits: they closed the page.
    fn again(&self) {}
}

pub struct Browser {
    /// Tests: the address goes in here instead of to a browser.
    file: Option<PathBuf>,
    /// What the player should read (`saves.txt`).
    say: Box<dyn Fn(&str) + Send + Sync>,
    again: AtomicBool,
}

impl Browser {
    pub fn new(file: Option<PathBuf>, say: Box<dyn Fn(&str) + Send + Sync>) -> Browser {
        Browser { file, say, again: AtomicBool::new(false) }
    }

    fn open(&self, address: &str) -> Result<(), Refuse> {
        let good = match &self.file {
            Some(file) => std::fs::write(file, address).is_ok(),
            None => open_browser(address),
        };
        log::event("sign_in_page", if good { "opened" } else { "no_browser" });
        if !good {
            return Err(Refuse(503, "sign_in_no_browser"));
        }
        (self.say)("Log in with Discord on the page that opens in your browser now. Then come back to the game.");
        Ok(())
    }

    fn wait(&self, server: &Server, upstream: &Upstream) -> Result<Tokens, Refuse> {
        let no_port = Refuse(503, "sign_in_no_port");
        let (state, verifier) = (secret()?, secret()?);
        let listener = net::listen_loopback(0).map_err(|_| no_port)?;
        let port = listener.local_addr().map_err(|_| no_port)?.port();
        let address = format!("{}{API}/auth/authorize?port={port}&state={state}&code_challenge={}", server.url(),
                              base64url(&sha256(verifier.as_bytes())));
        self.again.store(false, Ordering::Release);
        self.open(&address)?;
        let until = Instant::now() + WHOLE;
        let mut waiting: Vec<TcpStream> = Vec::new();
        loop {
            if upstream.stop.stopped() {
                return Err(Refuse(503, "stopping"));
            }
            if Instant::now() >= until {
                return Err(Refuse(503, "sign_in_too_late"));
            }
            if self.again.swap(false, Ordering::AcqRel) {
                let _ = self.open(&address); // the first page still counts
            }
            let raw = |socket: &TcpStream| (socket.as_raw_socket() as usize, POLLRDNORM);
            let sockets: Vec<_> = std::iter::once((listener.as_raw_socket() as usize, POLLRDNORM)).chain(waiting.iter().map(raw)).collect();
            let ready = net::poll(&sockets, Duration::from_millis(100));
            // From the end, so that the places before it stay right.
            for at in (0..waiting.len()).rev().filter(|at| ready[at + 1] != 0) {
                let socket = waiting.remove(at);
                if let Some(result) = answer(socket, port, &state, &verifier, server, upstream) {
                    return result;
                }
            }
            if ready[0] != 0 {
                if let Ok((socket, _)) = net::accept(&listener) {
                    if waiting.len() >= WAITING {
                        waiting.remove(0);
                    }
                    waiting.push(socket);
                }
            }
        }
    }
}

impl SignIn for Browser {
    fn sign_in(&self, server: &Server, upstream: &Upstream) -> Result<Tokens, Refuse> {
        let result = self.wait(server, upstream);
        match &result {
            Ok(tokens) => (self.say)(&format!("You are logged in{}.", named(&tokens.player))),
            Err(Refuse(_, "stopping")) => {}
            Err(why) => (self.say)(&format!("You are not logged in: {} To try again, click \"Log in\" in the Options window of the game, \
                                             or start the game again.", reason(why.1))),
        }
        result
    }

    fn again(&self) {
        self.again.store(true, Ordering::Release);
    }
}

/// " as Mayor", for a name from the server.
fn named(player: &str) -> String {
    let name: String = player.chars().filter(|c| c.is_alphanumeric() || " _.-".contains(*c)).take(40).collect();
    if name.trim().is_empty() { String::new() } else { format!(" as {name}") }
}

fn base64url(data: &[u8]) -> String {
    openssl::base64::encode_block(data).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn secret() -> Result<String, Refuse> {
    let mut data = [0_u8; 32];
    openssl::rand::rand_bytes(&mut data).map_err(|_| Refuse(503, "no_random_numbers"))?;
    Ok(base64url(&data))
}

fn open_browser(address: &str) -> bool {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, address) = (wide("open"), wide(address));
    // SAFETY: two texts that end with a zero and outlive the call. COM belongs to this thread alone, and is
    // only left when it was entered here.
    unsafe {
        let com = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
        AllowSetForegroundWindow(ASFW_ANY); // the browser may come before the game's window
        let result = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), address.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
        if com >= 0 {
            CoUninitialize();
        }
        result as usize > 32
    }
}

/// What a request to the one-time address is.
#[derive(Debug, PartialEq)]
enum Callback {
    /// Not the answer to this login: status and sentence, and the wait goes on.
    Other(u16, &'static str),
    Refused(&'static str),
    Code(String),
}

fn read(head: &Head, port: u16, state: &str) -> Callback {
    const OTHER: &str = "This address is only used during a login.";
    let hosts: Vec<&str> = head.all("host").collect();
    if head.method != "GET" || hosts != [format!("127.0.0.1:{port}")] {
        return Callback::Other(400, OTHER);
    }
    let Some(("/callback", query)) = head.target.split_once('?') else { return Callback::Other(404, OTHER) };
    // Everything the server sends here is made of these letters, so nothing has to be decoded.
    let value = |name: &str| {
        let mut all = query.split('&').filter_map(|part| part.split_once('=')).filter(|(n, _)| *n == name).map(|(_, v)| v);
        let first = all.next().filter(|v| (1..=512).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b)));
        first.filter(|_| all.next().is_none())
    };
    let same = value("state").is_some_and(|got| got.len() == state.len() && openssl::memcmp::eq(got.as_bytes(), state.as_bytes()));
    if !same {
        return Callback::Other(400, "This page belongs to an older login. Go back to the game and log in again.");
    }
    match value("code") {
        Some(code) => Callback::Code(code.to_string()),
        None => Callback::Refused(refusal(value("error").unwrap_or(""))),
    }
}

/// The server's word as one of ours: nothing from outside gets into the log.
fn refusal(word: &str) -> &'static str {
    ["access_denied", "banned", "closed", "discord_error", "discord_unavailable", "name_unavailable", "not_invited", "server_busy",
     "server_error"].into_iter().find(|known| *known == word).unwrap_or("sign_in_refused")
}

/// For the player.
fn reason(word: &str) -> &'static str {
    match word {
        "access_denied" => "the login was cancelled at Discord.",
        "banned" => "this account may not play on this server.",
        "closed" => "this server takes no new players now.",
        "not_invited" => "this Discord account is not invited to this server.",
        "name_unavailable" => "the server could not make a player name for this account. Tell the server operator.",
        "discord_error" | "discord_unavailable" => "Discord did not answer as it should. Try again in a few minutes.",
        "sign_in_too_late" => "the login was not finished in five minutes.",
        "sign_in_no_browser" => "your browser did not open. Set a default browser in the settings of Windows.",
        "sign_in_no_port" => "Windows gave no free port for the answer of the browser.",
        "sign_in_refused" => "the server did not accept the login.",
        _ => "the server could not be reached or is busy. Try again in a few minutes.",
    }
}

/// One connection that has something to say. `Some`: the login is over.
fn answer(socket: TcpStream, port: u16, state: &str, verifier: &str, server: &Server, upstream: &Upstream) -> Option<Result<Tokens, Refuse>> {
    let mut wire = Wire::new(Conn::Plain(Stream::new(socket, upstream.stop.clone(), ASK, Duration::from_secs(1)).ok()?));
    let raw = wire.read_head(16 * 1024).ok()?;
    let asked = Head::request(&raw).map_or(Callback::Other(400, "This address is only used during a login."), |head| read(&head, port, state));
    let result = match asked {
        Callback::Other(status, text) => {
            page(&mut wire, status, "Not a login", text);
            return None;
        }
        Callback::Refused(word) => Err(Refuse(403, word)),
        Callback::Code(code) => redeem(&code, verifier, server, upstream),
    };
    match &result {
        Ok(tokens) => page(&mut wire, 200, "You are logged in",
                           &format!("Welcome{}. You can close this page and go back to SimCity.", named(&tokens.player).replacen(" as", ",", 1))),
        Err(why) => page(&mut wire, 200, "You are not logged in", &format!("Sorry, {} You can close this page and go back to SimCity.", reason(why.1))),
    }
    Some(result)
}

/// The one-time code for the tokens. It works once, so there is no second try.
fn redeem(code: &str, verifier: &str, server: &Server, upstream: &Upstream) -> Result<Tokens, Refuse> {
    let asked = now();
    let body = json!({"grant_type": "authorization_code", "code": code, "code_verifier": verifier});
    let (head, doc) = upstream.json(server, "POST", &format!("{API}/auth/token"), None, None, Some(&body), REDEEM, REDEEM_GRACE)?;
    if head.status == 401 || (matches!(head.status, 400 | 403) && doc.is_some()) {
        return Err(Refuse(403, refusal(doc.as_ref().and_then(|d| d["error"].as_str()).unwrap_or(""))));
    }
    tokens_from(head.status, doc.as_ref(), asked).ok_or(Refuse(503, "login_service"))
}

/// `text` has no markup in it: fixed sentences, and a name that `named` has cleaned.
fn page(wire: &mut Wire, status: u16, title: &str, text: &str) {
    const STYLE: &str = "body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;color:#23343e;\
                         background:#8fd3f0;font:18px/1.5 'Segoe UI',sans-serif}main{max-width:470px;margin:20px;padding:24px 28px;\
                         background:#f7f9fa;border-radius:16px}h1{margin:0 0 10px;font-size:28px}p{margin:0}";
    let body = format!("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
                        content=\"width=device-width\"><title>{title} - OpenRegions</title><style>{STYLE}</style></head>\
                        <body><main><h1>{title}</h1><p>{text}</p></main></body></html>");
    let head = format!("HTTP/1.1 {status} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
                        Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; \
                        style-src 'sha256-{}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
                       http::reason(status), body.len(), openssl::base64::encode_block(&sha256(STYLE.as_bytes())));
    wire.allow(ASK); // the exchange with the server took its own time
    let _ = wire.conn.write_all(head.as_bytes()).and_then(|()| wire.conn.write_all(body.as_bytes()));
    wire.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(line: &str, host: &str) -> Callback {
        let raw = format!("{line} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        read(&Head::request(raw.as_bytes()).unwrap(), 5000, "the-state")
    }

    #[test]
    fn only_the_answer_to_this_login_counts() {
        let good = "127.0.0.1:5000";
        assert_eq!(ask("GET /callback?code=abc&state=the-state", good), Callback::Code("abc".into()));
        assert_eq!(ask("GET /callback?state=the-state&error=not_invited", good), Callback::Refused("not_invited"));
        assert_eq!(ask("GET /callback?state=the-state&error=%3Cb%3E", good), Callback::Refused("sign_in_refused"));
        assert_eq!(ask("GET /callback?state=the-state", good), Callback::Refused("sign_in_refused"));
        for (line, host) in [
            ("GET /callback?code=abc&state=the-stat3", good), ("GET /callback?code=abc", good), ("GET /callback", good),
            ("GET /callback?code=abc&state=the-state&state=the-state", good), ("POST /callback?code=abc&state=the-state", good),
            ("GET /other?code=abc&state=the-state", good), ("GET /callback?code=abc&state=the-state", "localhost:5000"),
            ("GET /callback?code=abc&state=the-state", "127.0.0.1:5001"), ("GET /callback?code=abc&state=the-state", "evil.example"),
        ] {
            assert!(matches!(ask(line, host), Callback::Other(..)), "{line} {host}");
        }
    }

    #[test]
    fn secrets_have_the_form_that_the_server_wants() {
        let (a, b) = (secret().unwrap(), secret().unwrap());
        assert!(a != b && a.len() == 43 && a.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)));
        // The example of RFC 7636, appendix B.
        assert_eq!(base64url(&sha256(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn a_name_brings_no_markup() {
        assert_eq!(named("<b>Mayor</b> 1"), " as bMayorb 1");
        assert_eq!(named("<>"), "");
    }
}
