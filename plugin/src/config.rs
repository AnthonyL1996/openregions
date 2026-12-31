//! Settings: `%LOCALAPPDATA%\OpenRegions\plugin\plugin.conf`, lines of `name = value`.
//! A build for players has its server built in (`build.rs`) and needs no file. Any other build has no
//! server of its own: without the file it opens no port and contacts nobody.

use std::path::{Path, PathBuf};

/// The build of `first-run/`: it knows no other server than one on this PC, whatever the settings say.
pub const ONLY_THIS_PC: Option<&str> = option_env!("OPENREGIONS_ONLY_THIS_PC");

/// `[openregions-release server=https://host version=1.2.3]`: only in a build for players. The script that packs the
/// download looks for this text, so it is also where the address is read from: it cannot be there without working.
const RELEASE: Option<&str> = option_env!("OPENREGIONS_RELEASE");

/// What the game calls the server, when the settings do not say it: a build for one server has its name built in.
const SERVER_NAME: Option<&str> = option_env!("OPENREGIONS_SERVER_NAME");

/// Shown in the game's own pages, so only plain signs (as `NAME_RE` in `tools/player-helper/game_packages.py`).
fn good_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b" .-".contains(&b);
    (1..=32).contains(&name.len()) && name.bytes().all(plain) && name.as_bytes()[0].is_ascii_alphanumeric()
}

fn built_in() -> Option<&'static str> {
    server_in(std::hint::black_box(RELEASE)?)
}

fn server_in(release: &str) -> Option<&str> {
    release.split_once(" server=")?.1.split_once(' ').map(|(server, _)| server)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub tls: bool,
    pub host: String,
    pub port: u16,
}

impl Server {
    /// `scheme://host[:port][path]`: the server and the path. Plain addresses are for tests and
    /// only on this PC; everything else needs TLS and a host name.
    fn split(url: &str, secure: &str, plain: &str) -> Result<(Server, String), String> {
        let (scheme, rest) = url.trim().split_once("://").ok_or("not a full address")?;
        let scheme = scheme.to_ascii_lowercase();
        let tls = scheme == secure || scheme == "https";
        if !tls && scheme != plain {
            return Err(format!("must start with {secure}://"));
        }
        let (authority, path) = match rest.find('/') {
            Some(at) => (&rest[..at], &rest[at..]),
            None => (rest, ""),
        };
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                (host, port.parse::<u16>().ok().filter(|p| *p != 0).ok_or("bad port")?)
            }
            Some(_) => return Err("bad port".into()),
            None => (authority, if tls { 443 } else { 80 }),
        };
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let good = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-';
        if host.is_empty() || host.len() > 253 || !host.bytes().all(good) {
            return Err("no valid host name".into());
        }
        if !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)) {
            return Err("unexpected path".into());
        }
        if tls && host.parse::<std::net::Ipv4Addr>().is_ok() {
            return Err("must be a host name, not an IP address".into());
        }
        if ONLY_THIS_PC.is_some() && host != "127.0.0.1" && host != "localhost" {
            return Err("this test build only knows a server on this PC".into());
        }
        if !tls && host != "127.0.0.1" && host != "localhost" {
            return Err("without TLS only this PC is allowed".into());
        }
        Ok((Server { tls, host, port }, path.to_string()))
    }

    pub fn parse(url: &str) -> Result<Server, String> {
        let (server, path) = Server::split(url, "https", "http")?;
        if !path.is_empty() && path != "/" {
            return Err("must not contain a path".into());
        }
        Ok(server)
    }

    /// The address of the live connection; an empty path means the game's own.
    pub fn parse_ws(url: &str) -> Result<(Server, String), String> {
        let (server, path) = Server::split(url, "wss", "ws")?;
        let path = path.trim_end_matches('/');
        let path = if path.is_empty() { crate::http::STREAMING_PATH } else { path };
        Ok((server, path.to_string()))
    }

    /// The login goes to the live address too, so only this host, or a name beside or below it.
    pub fn same_site(&self, other: &Server) -> bool {
        let labels: Vec<&str> = self.host.split('.').collect();
        let parent = if labels.len() >= 3 { labels[1..].join(".") } else { self.host.clone() };
        other.tls == self.tls
            && (other.host == self.host || other.host.ends_with(&format!(".{parent}")))
    }

    pub fn on_this_pc(&self) -> bool {
        self.host == "127.0.0.1" || self.host == "localhost"
    }

    fn default_port(&self) -> u16 {
        if self.tls { 443 } else { 80 }
    }

    pub fn authority(&self) -> String {
        if self.port == self.default_port() {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The same text as `ServerBase.url` in `openscp_login.py`; it names the stored login.
    pub fn url(&self) -> String {
        format!("{}://{}", if self.tls { "https" } else { "http" }, self.authority())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// 0: any free one; the game is told in memory.
    pub list_port: u16,
    pub tls_port: u16,
    pub server: Server,
    /// `None`: the server's `/openscp/v1/info` tells.
    pub ws: Option<(Server, String)>,
    /// Replaces the trusted roots (tests).
    pub ca_file: Option<PathBuf>,
    pub max_connections: usize,
    /// `None`: the folder of the running game.
    pub game_dir: Option<PathBuf>,
    /// Tests: the address for the browser login goes into this file and no browser opens. Only with a server on this PC.
    pub browser_file: Option<PathBuf>,
    /// Tell the server which expansions the player has; the server decides what a city gets. A build for players does it
    /// unless the file says `off`, any other build only when the file says `on`.
    pub expansions: bool,
    /// The server's name in the game; "" leaves the game's own.
    pub server_name: String,
    /// The login in the game's start window (`page.rs`).
    pub start_window: bool,
}

pub fn data_dir() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    root.is_absolute().then(|| root.join("OpenRegions").join("plugin"))
}

pub fn load(dir: &Path) -> Result<Option<Config>, String> {
    match std::fs::read_to_string(dir.join("plugin.conf")) {
        Ok(text) => parse(&text).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => built_in().map(|_| parse("")).transpose(),
        Err(error) => Err(format!("not readable ({:?})", error.kind())),
    }
}

pub fn parse(text: &str) -> Result<Config, String> {
    parse_with(text, built_in())
}

fn parse_with(text: &str, built_in: Option<&str>) -> Result<Config, String> {
    let (mut list_port, mut tls_port, mut max_connections) = (0_u16, 443_u16, 64_usize);
    let (mut server, mut ws, mut ca_file, mut game_dir, mut browser_file) = (None, None, None, None, None);
    let (mut expansions, mut start_window) = (built_in.is_some(), true);
    let mut server_name = SERVER_NAME.filter(|name| good_name(name)).unwrap_or("").to_string();
    let mut seen: Vec<&str> = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |why: &str| format!("line {}: {why}", index + 1);
        let (name, value) = line.split_once('=').ok_or_else(|| at("no '='"))?;
        let (name, value) = (name.trim(), value.trim());
        if seen.contains(&name) {
            return Err(at("given twice"));
        }
        seen.push(name);
        let port = || value.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| at("bad port"));
        let file = || Some(PathBuf::from(value)).filter(|p| p.is_absolute()).ok_or_else(|| at("not a full path"));
        match name {
            "list_port" if value == "0" => list_port = 0,
            "list_port" => list_port = port()?,
            "tls_port" => tls_port = port()?,
            "server" => server = Some(Server::parse(value).map_err(|e| at(&e))?),
            "ws" => ws = Some(Server::parse_ws(value).map_err(|e| at(&e))?),
            "ca_file" => ca_file = Some(file()?),
            "game_dir" => game_dir = Some(file()?),
            "browser_file" => browser_file = Some(file()?),
            "expansions" | "start_window" => {
                let on = match value {
                    "on" => true,
                    "off" => false,
                    _ => return Err(at("on or off")),
                };
                if name == "expansions" { expansions = on } else { start_window = on }
            }
            "server_name" if good_name(value) => server_name = value.to_string(),
            "server_name" => return Err(at("letters, digits, spaces, dots and hyphens, 32 at most")),
            "max_connections" => {
                max_connections = value.parse().ok().filter(|n| (4..=256).contains(n)).ok_or_else(|| at("4 to 256"))?;
            }
            _ => return Err(at("unknown name")),
        }
    }
    if list_port == tls_port {
        return Err("list_port and tls_port are the same".into());
    }
    let server = match (server, built_in) {
        (Some(server), _) => server,
        (None, Some(url)) => Server::parse(url)?,
        (None, None) => return Err("no server".into()),
    };
    if browser_file.is_some() && !server.on_this_pc() {
        return Err("browser_file is only for a server on this PC".into());
    }
    // The login goes there too.
    if ws.as_ref().is_some_and(|(place, _)| !server.same_site(place)) {
        return Err("ws belongs to another site than server".into());
    }
    Ok(Config { list_port, tls_port, server, ws, ca_file, max_connections, game_dir, browser_file, expansions, server_name, start_window })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let s = Server::parse("https://Play.Example.com.:443/").unwrap();
        assert_eq!(s.url(), "https://play.example.com");
        assert_eq!(Server::parse("https://a.example:8443").unwrap().url(), "https://a.example:8443");
        assert!(Server::parse("http://127.0.0.1:5000").is_ok());
        for bad in ["http://example.com", "https://1.2.3.4", "https://u@h.example", "https://h/x",
                    "https://h:0", "https://h:x", "ftp://h", "h", "https://", "https://h?x=1"] {
            assert!(Server::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn live_address_stays_on_the_same_site() {
        let base = Server::parse("https://play.example.com").unwrap();
        for (url, good) in [("wss://play.example.com/x", true), ("wss://ws.example.com", true),
                            ("wss://example.com", false), ("wss://evil.com", false),
                            ("wss://evilexample.com", false), ("ws://localhost", false)] {
            let (server, _) = Server::parse_ws(url).unwrap();
            assert_eq!(base.same_site(&server), good, "{url}");
        }
        let two = Server::parse("https://example.com").unwrap();
        assert!(!two.same_site(&Server::parse("https://other.com").unwrap()));
        assert_eq!(Server::parse_ws("wss://h.example").unwrap().1, "/simcity/streaming");
    }

    #[test]
    fn files() {
        let c = parse("# x\nserver = https://h.example\nlist_port=1234\r\n").unwrap();
        assert_eq!((c.list_port, c.tls_port, c.expansions), (1234, 443, false));
        for (word, on) in [("on", true), ("off", false)] {
            assert_eq!(parse(&format!("server=https://h.example\nexpansions = {word}")).unwrap().expansions, on);
        }
        let c = parse("server=https://h.example\nserver_name = OpenRegions Europe West\nstart_window = off").unwrap();
        assert_eq!((c.server_name.as_str(), c.start_window), ("OpenRegions Europe West", false));
        for name in ["", "<b>", " x\"", "a_b", &"a".repeat(33)] {
            assert!(parse(&format!("server=https://h.example\nserver_name={name}")).is_err(), "{name}");
        }
        for bad in ["", "server=https://h.example\nserver=https://i.example", "nope=1",
                    "server=https://h.example\ntls_port=0", "server=https://h.example\nlist_port=443",
                    "server=https://h.example\nbrowser_file=C:\\x", "server=https://h.example\nws=wss://other.net", "server=https://h.example\nexpansions=1"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn a_build_for_players_needs_no_file() {
        let url = server_in("[openregions-release server=https://play.example.org version=1.2.3]").unwrap();
        assert_eq!(url, "https://play.example.org");
        assert_eq!(parse_with("", Some(url)).unwrap().server.url(), url);
        assert_eq!(parse_with("expansions=on", Some(url)).unwrap().server.url(), url);
        assert_eq!(parse_with("server=http://127.0.0.1:1", Some(url)).unwrap().server.url(), "http://127.0.0.1:1");
        assert!(parse_with("", None).is_err());
    }

    #[test]
    fn only_a_build_for_players_reports_expansions_by_itself() {
        let players = Some("https://play.example.org");
        let on = |text, built_in| parse_with(text, built_in).unwrap().expansions;
        assert!(on("", players));
        assert!(on("tls_port = 8443", players));
        assert!(!on("expansions = off", players));
        assert!(!on("server = https://h.example", None));
        assert!(on("server = https://h.example\nexpansions = on", None));
    }
}
