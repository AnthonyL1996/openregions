//! The server list the game asks for first (`tools/player-helper/server_list.py`).

use crate::http::{self, Head};
use crate::net::Wire;
use std::io::Write as _;
use std::time::Duration;

/// The game's address for this plugin's front door.
fn door(tls_port: u16) -> String {
    if tls_port == 443 { "127.0.0.1".into() } else { format!("127.0.0.1:{tls_port}") }
}

pub fn worlds(tls_port: u16) -> String {
    let door = door(tls_port);
    serde_json::json!({"version": 4, "hosts": [{
        "Desc": "OpenSCP Local", "name": "0x0f3b425d", "url": door, "game": door,
        "websocket": door, "telemetry": format!("http://{door}/telemetryevent"), "news": door,
        "statuses": [{"status": "available"}], "id": 1, "sort": 0}]})
    .to_string()
}

/// Answer one request; returns the status for the log.
pub fn serve(wire: &mut Wire, tls_port: u16) -> Option<u16> {
    wire.allow(Duration::from_secs(10));
    let raw = wire.read_head(http::MAX_HEAD).ok()?;
    let head = Head::request(&raw).ok();
    let (status, body) = match &head {
        None => (400, "{}".to_string()),
        Some(h) if h.method != "GET" && h.method != "HEAD" => (405, "{}".to_string()),
        Some(h) if http::normalize(&h.target) == "/parallelworlds.json" => (200, worlds(tls_port)),
        Some(_) => (404, "{}".to_string()),
    };
    let mut answer = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        http::reason(status),
        body.len()
    );
    if head.is_none_or(|h| h.method != "HEAD") {
        answer.push_str(&body);
    }
    wire.conn.write_all(answer.as_bytes()).ok()?;
    wire.finish();
    Some(status)
}
