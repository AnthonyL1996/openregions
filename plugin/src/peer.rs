//! Who is at the other end of a loopback connection: only the game's own process is served.

use std::net::SocketAddr;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows_sys::Win32::Networking::WinSock::AF_INET;

/// The process that owns the socket `client`, connected to `server` on this PC.
fn owner(client: SocketAddr, server: SocketAddr) -> Option<u32> {
    let (SocketAddr::V4(client), SocketAddr::V4(server)) = (client, server) else {
        return None;
    };
    // u32 cells keep the rows aligned.
    let mut table: Vec<u32> = vec![0; 8 * 1024];
    for _ in 0..6 {
        let mut bytes = (table.len() * 4) as u32;
        // SAFETY: the buffer is `bytes` long, and the call writes no more than that.
        let status = unsafe {
            GetExtendedTcpTable(table.as_mut_ptr().cast(), &mut bytes, 0, u32::from(AF_INET),
                                TCP_TABLE_OWNER_PID_CONNECTIONS, 0)
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            table.resize(bytes as usize / 4 + 4096, 0);
            continue;
        }
        if status != NO_ERROR {
            return None;
        }
        const CELLS: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
        let count = (table[0] as usize).min((table.len() - 1) / CELLS);
        // state, local address, local port, remote address, remote port, process
        return table[1..1 + count * CELLS].chunks_exact(CELLS).find_map(|row| {
            let port = |cell: u32| u16::from_be(cell as u16);
            let addr = |cell: u32| std::net::Ipv4Addr::from(cell.to_ne_bytes());
            (addr(row[1]) == *client.ip() && port(row[2]) == client.port()
                && addr(row[3]) == *server.ip() && port(row[4]) == server.port())
            .then_some(row[5])
        });
    }
    None
}

pub fn is_this_process(client: SocketAddr, server: SocketAddr) -> bool {
    client.ip().is_loopback() && owner(client, server) == Some(std::process::id())
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        assert!(super::is_this_process(peer, server.local_addr().unwrap()));
        drop(client);
        let wrong = "127.0.0.1:1".parse().unwrap();
        assert!(!super::is_this_process(wrong, server.local_addr().unwrap()));
    }
}
