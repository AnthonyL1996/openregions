//! Sockets: the loopback listeners, one connection with or without TLS, and buffered reading.

use openssl::ssl::{ErrorCode, SslStream};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::{AsRawSocket, FromRawSocket};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, INVALID_SOCKET, IPPROTO_TCP, LINGER, POLLRDNORM, POLLWRNORM, SO_LINGER, SO_EXCLUSIVEADDRUSE, SOCK_STREAM,
    SOCKADDR_IN, SOL_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA,
    WSAGetLastError, WSAPOLLFD, WSAPoll, WSASocketW, WSAStartup, bind, listen, setsockopt,
};

/// One wait for the other side, inside the time a request may take in all.
pub const STEP: Duration = Duration::from_secs(30);

/// A listener on 127.0.0.1 only, on a port that no other program can share afterwards.
pub fn listen_loopback(port: u16) -> io::Result<TcpListener> {
    let fail = || unsafe { io::Error::from_raw_os_error(WSAGetLastError()) };
    // SAFETY: plain Winsock calls with valid pointers and their right lengths. The socket
    // belongs to the `TcpListener` right after it was made, so it is closed on every path.
    unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        let status = WSAStartup(0x0202, &mut data);
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        let socket = WSASocketW(i32::from(AF_INET), SOCK_STREAM, IPPROTO_TCP, std::ptr::null(), 0,
                                WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if socket == INVALID_SOCKET {
            return Err(fail());
        }
        let listener = TcpListener::from_raw_socket(socket as _);
        let on = 1_i32;
        let address = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: port.to_be(),
            sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes([127, 0, 0, 1]) } },
            sin_zero: [0; 8],
        };
        if setsockopt(socket, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&raw const on).cast(), 4) != 0
            || bind(socket, (&raw const address).cast(), size_of::<SOCKADDR_IN>() as i32) != 0
            || listen(socket, 64) != 0
        {
            return Err(fail());
        }
        listener.set_nonblocking(true)?;
        Ok(listener)
    }
}

pub fn accept(listener: &TcpListener) -> io::Result<(TcpStream, SocketAddr)> {
    let (stream, peer) = listener.accept()?;
    // SAFETY: a live socket handle. A program the game starts must not keep it open.
    unsafe { SetHandleInformation(stream.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0) };
    Ok((stream, peer))
}

/// Wait until one of the sockets is ready: (socket, wanted events), as `WSAPoll` has them.
pub fn poll(sockets: &[(usize, i16)], wait: Duration) -> Vec<i16> {
    let mut fds: Vec<WSAPOLLFD> =
        sockets.iter().map(|(fd, events)| WSAPOLLFD { fd: *fd as _, events: *events, revents: 0 }).collect();
    // SAFETY: the pointer and the count describe `fds`.
    if unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, wait.as_millis() as i32) } < 0 {
        std::thread::sleep(Duration::from_millis(20)); // never spin on a failing call
    }
    fds.iter().map(|fd| fd.revents).collect()
}

/// The outcome of one try on a socket that never waits.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Moved(usize),
    WantRead,
    WantWrite,
    Closed,
}

/// Says that the plugin has to stop, and since when.
#[derive(Default)]
pub struct Stop(OnceLock<Instant>);

impl Stop {
    pub fn stop(&self) {
        let _ = self.0.set(Instant::now());
    }

    pub fn stopped(&self) -> bool {
        self.over(Duration::ZERO)
    }

    fn over(&self, grace: Duration) -> bool {
        self.0.get().is_some_and(|since| since.elapsed() >= grace)
    }
}

/// A socket whose waits end in time. Windows does not wake a waiting `recv` when another thread
/// shuts the socket down, so nothing here ever waits inside a socket call: the socket itself never
/// blocks, and each wait looks at `stop` and at the clock ten times a second.
pub struct Stream {
    socket: TcpStream,
    stop: Arc<Stop>,
    /// This much longer after the stop; for an exchange that must not be cut in the middle.
    grace: Duration,
    /// One wait, and the end of everything.
    step: Duration,
    until: Instant,
    /// `false`: "would block" goes to the caller, who waits for several sockets at once.
    waits: bool,
}

impl Stream {
    pub fn new(socket: TcpStream, stop: Arc<Stop>, time: Duration, grace: Duration) -> io::Result<Stream> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        Ok(Stream { socket, stop, grace, step: STEP, until: Instant::now() + time, waits: true })
    }

    /// Everything has to end this long from now.
    pub fn allow(&mut self, time: Duration) {
        self.until = Instant::now() + time;
    }

    fn wait(&self, events: i16) -> io::Result<()> {
        let end = self.until.min(Instant::now() + self.step);
        loop {
            if self.stop.over(self.grace) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let slice = left.clamp(Duration::from_millis(1), Duration::from_millis(100));
            if poll(&[(self.socket.as_raw_socket() as usize, events)], slice)[0] != 0 {
                return Ok(());
            }
        }
    }

    fn run(&mut self, events: i16, mut call: impl FnMut(&mut TcpStream) -> io::Result<usize>) -> io::Result<usize> {
        loop {
            // Also for a side that always has something: it must not outrun the end.
            if self.waits && (self.stop.over(self.grace) || Instant::now() >= self.until) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match call(&mut self.socket) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && self.waits => self.wait(events)?,
                result => return result,
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.run(POLLRDNORM, |socket| socket.read(out))
    }
}

impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.run(POLLWRNORM, |socket| socket.write(data))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Bytes that wait for a slow reader, in pieces: no single large block, which a full 32-bit
/// process may not have, and a `false` instead of a crash when there is no memory at all.
#[derive(Default)]
pub struct Pieces {
    list: VecDeque<Vec<u8>>,
    /// Already taken from the first piece.
    at: usize,
    len: usize,
}

impl Pieces {
    const SIZE: usize = 32 * 1024;

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let room = self.list.back().map_or(0, |last| last.capacity() - last.len());
            if room == 0 {
                let mut piece = Vec::new();
                if self.list.try_reserve(1).is_err() || piece.try_reserve_exact(Self::SIZE).is_err() {
                    return false;
                }
                self.list.push_back(piece);
                continue;
            }
            let (now, later) = data.split_at(room.min(data.len()));
            if let Some(last) = self.list.back_mut() {
                last.extend_from_slice(now);
            }
            self.len += now.len();
            data = later;
        }
        true
    }

    pub fn front(&self) -> &[u8] {
        self.list.front().map_or(&[], |first| &first[self.at..])
    }

    /// The first `n` bytes of `front` are done.
    pub fn advance(&mut self, n: usize) {
        self.at += n;
        self.len -= n;
        if self.front().is_empty() {
            self.list.pop_front();
            self.at = 0;
        }
    }
}

pub enum Conn {
    Plain(Stream),
    Tls(Box<SslStream<Stream>>),
}

impl Conn {
    fn stream(&self) -> &Stream {
        match self {
            Conn::Plain(stream) => stream,
            Conn::Tls(stream) => stream.get_ref(),
        }
    }

    fn stream_mut(&mut self) -> &mut Stream {
        match self {
            Conn::Plain(stream) => stream,
            Conn::Tls(stream) => stream.get_mut(),
        }
    }

    pub fn raw(&self) -> usize {
        self.stream().socket.as_raw_socket() as usize
    }

    pub fn stopped(&self) -> bool {
        self.stream().stop.stopped()
    }

    /// From now on only `try_read`, `try_write` and `close`.
    pub fn never_wait(&mut self) {
        self.stream_mut().waits = false;
    }

    pub fn try_read(&mut self, out: &mut [u8]) -> Step {
        match self {
            Conn::Plain(stream) => plain(stream.read(out), Step::WantRead),
            Conn::Tls(stream) => tls(stream.ssl_read(out)),
        }
    }

    pub fn try_write(&mut self, data: &[u8]) -> Step {
        match self {
            Conn::Plain(stream) => plain(stream.write(data), Step::WantWrite),
            Conn::Tls(stream) => tls(stream.ssl_write(data)),
        }
    }

    /// Say goodbye, also on a socket that never waits.
    pub fn close(&mut self) {
        self.stream_mut().step = Duration::from_secs(2);
        if let Conn::Tls(stream) = self {
            let _ = stream.shutdown();
        }
        let _ = self.stream().socket.shutdown(Shutdown::Write);
    }

    /// End with an error at the other side, so that half an answer is never taken for a whole one.
    fn reset(&self) {
        let now = LINGER { l_onoff: 1, l_linger: 0 };
        // SAFETY: a live socket and a structure of the size that is given. The socket is closed
        // right after this, when the connection is dropped.
        unsafe {
            setsockopt(self.raw() as _, SOL_SOCKET, SO_LINGER, (&raw const now).cast(), size_of::<LINGER>() as i32);
        }
    }
}

fn plain(result: io::Result<usize>, wait: Step) -> Step {
    match result {
        Ok(0) => Step::Closed,
        Ok(n) => Step::Moved(n),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => wait,
        Err(_) => Step::Closed,
    }
}

fn tls(result: Result<usize, openssl::ssl::Error>) -> Step {
    match result {
        Ok(0) => Step::Closed,
        Ok(n) => Step::Moved(n),
        Err(e) if e.code() == ErrorCode::WANT_READ => Step::WantRead,
        Err(e) if e.code() == ErrorCode::WANT_WRITE => Step::WantWrite,
        Err(_) => Step::Closed,
    }
}

impl Read for Conn {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(stream) => stream.read(out),
            Conn::Tls(stream) => stream.read(out),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(stream) => stream.write(data),
            Conn::Tls(stream) => stream.write(data),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A connection with a read buffer.
pub struct Wire {
    pub conn: Conn,
    /// The answer to this side stopped in the middle.
    pub broken: bool,
    buffer: Vec<u8>,
    at: usize,
}

impl Wire {
    pub fn new(conn: Conn) -> Wire {
        Wire { conn, broken: false, buffer: Vec::new(), at: 0 }
    }

    /// The whole exchange may take this long from now on.
    pub fn allow(&mut self, time: Duration) {
        self.conn.stream_mut().allow(time);
    }

    fn fill(&mut self) -> io::Result<usize> {
        if self.at > 0 {
            self.buffer.drain(..self.at);
            self.at = 0;
        }
        let old = self.buffer.len();
        self.buffer.resize(old + 16 * 1024, 0);
        let got = self.conn.read(&mut self.buffer[old..]);
        self.buffer.truncate(old + *got.as_ref().unwrap_or(&0));
        got
    }

    /// Bytes that arrived with something already read.
    pub fn take_buffered(&mut self) -> Vec<u8> {
        let rest = self.buffer.split_off(self.at);
        self.buffer.clear();
        self.at = 0;
        rest
    }

    fn read_until(&mut self, end: &[u8], limit: usize) -> io::Result<Vec<u8>> {
        let mut searched = 0_usize;
        loop {
            let have = &self.buffer[self.at..];
            let from = searched.saturating_sub(end.len());
            if let Some(found) = have[from..].windows(end.len()).position(|w| w == end) {
                let size = from + found + end.len();
                if size > limit {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let out = have[..size].to_vec();
                self.at += size;
                return Ok(out);
            }
            if have.len() >= limit {
                return Err(io::ErrorKind::InvalidData.into());
            }
            searched = have.len();
            if self.fill()? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// Up to and with the empty line. `InvalidData`: longer than `limit`.
    pub fn read_head(&mut self, limit: usize) -> io::Result<Vec<u8>> {
        self.read_until(b"\r\n\r\n", limit)
    }

    pub fn read_line(&mut self, limit: usize) -> io::Result<String> {
        let line = self.read_until(b"\r\n", limit + 2)?;
        Ok(line[..line.len() - 2].iter().map(|b| *b as char).collect())
    }

    pub fn read_some(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at == self.buffer.len() && self.fill()? == 0 {
            return Ok(0);
        }
        let have = &self.buffer[self.at..];
        let size = have.len().min(out.len());
        out[..size].copy_from_slice(&have[..size]);
        self.at += size;
        Ok(size)
    }

    /// End politely: a socket closed with unread bytes can throw away the answer just sent.
    pub fn finish(&mut self) {
        if self.broken {
            return self.conn.reset();
        }
        self.allow(Duration::from_secs(2));
        self.conn.close();
        let stream = self.conn.stream_mut();
        stream.step = Duration::from_millis(500);
        let mut sink = [0_u8; 4096];
        while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_keep_order_and_count() {
        let data: Vec<u8> = (0..200_000_u32).map(|i| (i * 7 % 251) as u8).collect();
        let (mut pieces, mut out) = (Pieces::default(), Vec::new());
        for part in data.chunks(777) {
            assert!(pieces.push(part));
            let n = pieces.front().len().min(500);
            out.extend_from_slice(&pieces.front()[..n]);
            pieces.advance(n);
        }
        assert_eq!(pieces.len(), data.len() - out.len());
        while !pieces.is_empty() {
            let part = pieces.front().to_vec();
            out.extend_from_slice(&part);
            pieces.advance(part.len());
        }
        assert!(out == data && pieces.front().is_empty() && pieces.push(b"x") && pieces.front() == b"x");
    }
}
