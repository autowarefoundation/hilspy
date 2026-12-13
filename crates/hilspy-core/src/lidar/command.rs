//! The HTTP command API of a Seyond sensor, for a simulated one.
//!
//! A client of the Seyond SDK (`get_pcd`, the ROS driver) opening a live
//! sensor first asks it over HTTP (`GET /command/?get_NAME`, port 8010) for
//! its versions, serial number, frame rate and UDP ports, and for the angle
//! table of COMPACT packets; it sets the reflectance and return modes
//! (`set_NAME=VALUE`). [`CommandServer`] answers those the way a sensor
//! does, so the SDK reads a simulated sensor's packets as a real one's.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::error::{Error, Result};

/// What a simulated sensor reports.
#[derive(Clone, Debug)]
pub struct SensorInfo {
    /// The angle table packet (COMPACT models).
    pub table: Option<Vec<u8>>,
    pub frame_rate: f64,
    /// The UDP port data packets go to.
    pub data_port: u16,
    /// `get_model`: the SDK's model letter (Falcon-K1 `k`, Falcon-K2 `f`)
    /// or the profile's model.
    pub model: String,
    pub serial: String,
}

/// An HTTP server answering a Seyond sensor's `/command/` requests.
#[derive(Debug)]
pub struct CommandServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CommandServer {
    /// Listen on `addr` (`HOST:PORT`; port 0 picks one).
    pub fn start(addr: &str, info: SensorInfo) -> Result<Self> {
        let bad = |e: String| Error::Config(format!("Seyond command server {addr}: {e}"));
        let at = addr
            .to_socket_addrs()
            .map_err(|e| bad(e.to_string()))?
            .next()
            .ok_or_else(|| bad("no address".into()))?;
        let listener = TcpListener::bind(at).map_err(|e| bad(e.to_string()))?;
        let addr = listener.local_addr().map_err(|e| bad(e.to_string()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let port = Arc::new(AtomicU16::new(info.data_port));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("hilspy-seyond-http".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Ok(c) = conn {
                        // One request per connection, as the SDK sends.
                        let _ = serve(c, &info, &port);
                    }
                }
            })
            .map_err(|e| bad(e.to_string()))?;
        Ok(Self {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    /// The address it listens on.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for CommandServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the accepting thread.
        let mut wake = self.addr;
        if wake.ip().is_unspecified() {
            wake.set_ip(match wake.ip() {
                IpAddr::V4(_) => [127, 0, 0, 1].into(),
                IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            });
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The body and status of a `/command/?QUERY` request.
fn answer(query: &str, info: &SensorInfo, port: &AtomicU16, peer: IpAddr) -> (u16, Vec<u8>) {
    let text = |s: String| (200, s.into_bytes());
    if let Some(set) = query.strip_prefix("set_") {
        // set_udp_ports_ip=DATA,MESSAGE,STATUS: where to send packets.
        if let Some(v) = set.strip_prefix("udp_ports_ip=") {
            if let Some(p) = v.split(',').next().and_then(|p| p.parse().ok()) {
                port.store(p, Ordering::Relaxed);
            }
        }
        // Modes and other settings are accepted and ignored.
        return text(String::new());
    }
    let Some(name) = query.strip_prefix("get_") else {
        return (404, Vec::new());
    };
    let name = name.split('=').next().unwrap_or_default();
    match name {
        "anglehv_table" => match &info.table {
            Some(t) => (200, t.clone()),
            None => (404, Vec::new()),
        },
        "sw_version" | "fw_version" => text(format!("hilspy-{}", env!("CARGO_PKG_VERSION"))),
        "command_line" => text("hilspy".into()),
        "status_interval_ms" => text("50".into()),
        "sn" => text(info.serial.clone()),
        "model" => text(info.model.clone()),
        "frame_rate" => text(format!("{}", info.frame_rate)),
        // Data, message and status ports, and the IP they go to.
        "udp_ports_ip" => {
            let p = port.load(Ordering::Relaxed);
            text(format!("{p},{p},{p},{peer}"))
        }
        // Normal work mode, its previous mode, status normal.
        "mode_status" => text("3,3,2,0".into()),
        _ => (404, Vec::new()),
    }
}

fn serve(mut c: TcpStream, info: &SensorInfo, port: &AtomicU16) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    c.set_write_timeout(Some(Duration::from_secs(5)))?;
    let peer = c.peer_addr()?.ip();
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = c.read(&mut buf)?;
        if n == 0 || req.len() > 64 * 1024 {
            return Ok(());
        }
        req.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(&req);
    let mut parts = line.lines().next().unwrap_or_default().split_whitespace();
    let (method, path) = (parts.next(), parts.next().unwrap_or_default());
    let (status, body) = match (method, path.split_once('?')) {
        (Some("GET"), Some(("/command/" | "/command", query))) => answer(query, info, port, peer),
        _ => (404, Vec::new()),
    };
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/octet-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    c.write_all(head.as_bytes())?;
    c.write_all(&body)?;
    c.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(addr: SocketAddr, path: &str) -> (u16, Vec<u8>) {
        let mut c = TcpStream::connect(addr).unwrap();
        write!(c, "GET {path} HTTP/1.1\r\nConnection: Closed\r\n\r\n").unwrap();
        let mut out = Vec::new();
        c.read_to_end(&mut out).unwrap();
        let end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&out[..end]).to_string();
        let status = head[9..12].parse().unwrap();
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .unwrap()
            .parse()
            .unwrap();
        let body = out[end + 4..].to_vec();
        assert_eq!(body.len(), len);
        (status, body)
    }

    #[test]
    fn answers_like_a_sensor() {
        let s = CommandServer::start(
            "127.0.0.1:0",
            SensorInfo {
                table: Some(vec![1, 2, 0, 3]),
                frame_rate: 10.0,
                data_port: 8010,
                model: "f".into(),
                serial: "HILSPY".into(),
            },
        )
        .unwrap();
        let a = s.local_addr();
        assert_eq!(
            get(a, "/command/?get_anglehv_table"),
            (200, vec![1, 2, 0, 3])
        );
        assert_eq!(get(a, "/command/?get_frame_rate").1, b"10");
        assert_eq!(get(a, "/command/?get_model").1, b"f");
        assert_eq!(
            get(a, "/command/?get_udp_ports_ip").1,
            b"8010,8010,8010,127.0.0.1"
        );
        assert_eq!(get(a, "/command/?set_udp_ports_ip=9000,9000,9000").0, 200);
        assert_eq!(
            get(a, "/command/?get_udp_ports_ip").1,
            b"9000,9000,9000,127.0.0.1"
        );
        assert_eq!(get(a, "/command/?set_return_mode=1").0, 200);
        assert_eq!(get(a, "/command/?get_nothing").0, 404);
        assert_eq!(get(a, "/other").0, 404);
        drop(s);
        assert!(TcpStream::connect(a).is_err());
    }
}
