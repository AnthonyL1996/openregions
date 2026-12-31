//! Connections to the server.

use crate::config::{ONLY_THIS_PC, Server};
use crate::http::{Body, Framing, Head, MAX_HEAD, Refuse};
use crate::net::{Conn, Stop, Stream, Wire};
use crate::tls;
use openssl::ssl::SslContext;
use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One address. Windows tries three times in this time; a stop has to wait for it.
const CONNECT: Duration = Duration::from_secs(8);

pub struct Upstream {
    pub context: SslContext,
    pub stop: Arc<Stop>,
}

impl Upstream {
    /// `time`: for all of the exchange, from now. `grace`: how long a stop leaves it alone.
    pub fn open(&self, server: &Server, time: Duration, grace: Duration) -> Result<Wire, Refuse> {
        let down = |what: &str| {
            crate::log::event("server_unreachable", what);
            Refuse(502, "server_unreachable")
        };
        let until = Instant::now() + time;
        let left = || until.saturating_duration_since(Instant::now());
        let addresses = (server.host.as_str(), server.port).to_socket_addrs().map_err(|_| down("name"))?;
        let connecting = Instant::now();
        let mut socket = None;
        for address in addresses {
            // "localhost" could be redirected in the hosts file: plain connections stay here.
            if (!server.tls || ONLY_THIS_PC.is_some()) && !address.ip().is_loopback() {
                continue;
            }
            if self.stop.stopped() || left().is_zero() || connecting.elapsed() >= CONNECT * 2 {
                break;
            }
            if let Ok(open) = TcpStream::connect_timeout(&address, CONNECT.min(left())) {
                socket = Some(open);
                break;
            }
        }
        if self.stop.stopped() {
            return Err(Refuse(503, "stopping")); // nothing was sent yet
        }
        let socket = socket.ok_or_else(|| down("connect"))?;
        let stream = Stream::new(socket, self.stop.clone(), left(), grace).map_err(|_| down("socket"))?;
        Ok(Wire::new(if server.tls {
            Conn::Tls(Box::new(tls::connect(&self.context, &server.host, stream).map_err(|e| down(&e))?))
        } else {
            Conn::Plain(stream)
        }))
    }

    /// One small JSON exchange of the plugin itself.
    pub fn json(
        &self, server: &Server, method: &str, path: &str, bearer: Option<&str>, session: Option<&str>,
        body: Option<&serde_json::Value>, time: Duration, grace: Duration,
    ) -> Result<(Head, Option<serde_json::Value>), Refuse> {
        let wire = &mut self.open(server, time, grace)?;
        let body = body.map(ToString::to_string).unwrap_or_default();
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nUser-Agent: openregions-plugin\r\nConnection: close\r\n",
            server.authority()
        );
        if let Some(token) = bearer {
            request += &format!("Authorization: Bearer {token}\r\n");
        }
        if let Some(session) = session {
            request += &format!("X-SimCity-Ajax-Cookie: sessionid={session}\r\n");
        }
        if method != "GET" {
            request += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len());
        }
        request += "\r\n";
        request += &body;
        let lost = Refuse(502, "server_lost");
        wire.conn.write_all(request.as_bytes()).map_err(|_| lost)?;
        let head = read_answer(wire)?;
        let framing = head.response_framing(method)?;
        let mut reader = Body::new(framing, 1024 * 1024, lost, lost)?;
        let (mut data, mut part) = (Vec::new(), [0_u8; 4096]);
        loop {
            match reader.read(wire, &mut part)? {
                0 => break,
                n => data.extend_from_slice(&part[..n]),
            }
        }
        let document = if framing == Framing::None { None } else { serde_json::from_slice(&data).ok() };
        Ok((head, document))
    }
}

/// The final answer head; "100 Continue" and its like are skipped.
pub fn read_answer(wire: &mut Wire) -> Result<Head, Refuse> {
    for _ in 0..5 {
        let raw = wire.read_head(MAX_HEAD).map_err(|e| match e.kind() {
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Refuse(504, "server_slow"),
            _ => Refuse(502, "server_lost"),
        })?;
        let head = Head::response(&raw)?;
        if head.status == 101 || head.status >= 200 {
            return Ok(head);
        }
    }
    Err(Refuse(502, "bad_answer"))
}
