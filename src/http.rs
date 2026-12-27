//! `--http`: the latest readings as JSON at `GET /current`, for dashboards.
//! Read-only, for the local network.

use crate::protocol::Value;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Time a client gets to send its request.
const CLIENT_SECS: u64 = 3;
const MAX_REQUEST: usize = 8192;

/// Names in the JSON, and the readings they show.
const FIELDS: [(&str, &str); 7] = [
    ("temp_f", "temp_f"),
    ("humidity", "humidity_pct"),
    ("wind_mph", "wind_speed_mph"),
    ("wind_dir_deg", "wind_dir_deg"),
    ("gust_mph", "wind_gust_mph"),
    ("rain_rate_in_hr", "rain_rate_in_hr"),
    ("rain_count", "rain_count"),
];

/// Latest value of everything, shared with the web server.
#[derive(Clone, Default)]
pub struct Latest {
    pub id: Option<u8>,
    pub readings: BTreeMap<&'static str, Value>,
    pub rain_today_in: Option<f64>,
    pub battery_ok: Option<bool>,
    /// UTC, such as 2026-12-25T19:43:05Z.
    pub last_packet: Option<String>,
    /// Whether packets are coming in right now.
    pub receiving: bool,
}

impl Latest {
    pub fn json(&self) -> String {
        fn or_null<T: std::fmt::Display>(v: Option<T>) -> String {
            v.map_or("null".into(), |v| v.to_string())
        }
        let mut parts: Vec<(&str, String)> =
            FIELDS.iter().map(|(name, key)| (*name, or_null(self.readings.get(key)))).collect();
        parts.push(("rain_today_in", or_null(self.rain_today_in.map(Value::Float))));
        parts.push(("battery_ok", or_null(self.battery_ok)));
        parts.push(("last_packet", or_null(self.last_packet.as_ref().map(|t| format!("\"{t}\"")))));
        parts.push(("receiving", self.receiving.to_string()));
        parts.push(("station_id", or_null(self.id)));
        let body: Vec<String> = parts.iter().map(|(k, v)| format!("\"{k}\": {v}")).collect();
        format!("{{{}}}\n", body.join(", "))
    }
}

pub type Shared = Arc<Mutex<Latest>>;

/// Complete "8080" to an address on all interfaces.
pub fn address(text: &str) -> String {
    if text.contains(':') { text.to_string() } else { format!("0.0.0.0:{text}") }
}

/// Start serving in the background.
pub fn serve(address: &str, latest: Shared) -> Result<std::net::SocketAddr, String> {
    let fail = |e| format!("--http {address}: {e}");
    let listener = TcpListener::bind(address).map_err(fail)?;
    let bound = listener.local_addr().map_err(fail)?;
    std::thread::spawn(move || {
        // One client at a time is plenty here, and each one is cut off quickly.
        for client in listener.incoming() {
            match client {
                Ok(c) => _ = answer(c, &latest), // the client left: its problem
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
    Ok(bound)
}

fn answer(mut client: TcpStream, latest: &Shared) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(CLIENT_SECS);
    client.set_write_timeout(Some(Duration::from_secs(CLIENT_SECS)))?;
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || request.len() > MAX_REQUEST {
            return Ok(());
        }
        client.set_read_timeout(Some(left))?;
        match client.read(&mut chunk)? {
            0 => return Ok(()),
            n => request.extend_from_slice(&chunk[..n]),
        }
    }
    let line = String::from_utf8_lossy(&request);
    let mut words = line.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let (status, body) = match (method, target.split('?').next().unwrap_or("")) {
        ("GET" | "HEAD", "/current" | "/") => {
            let latest = latest.lock().unwrap_or_else(PoisonError::into_inner);
            ("200 OK", latest.json())
        }
        ("GET" | "HEAD", _) => ("404 Not Found", "{\"error\": \"try /current\"}\n".into()),
        _ => ("405 Method Not Allowed", "{\"error\": \"read-only\"}\n".into()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(head.as_bytes())?;
    if method != "HEAD" {
        client.write_all(body.as_bytes())?;
    }
    client.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(addr: std::net::SocketAddr, request: &str) -> String {
        let mut c = TcpStream::connect(addr).unwrap();
        c.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        c.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn serves_the_latest_readings() {
        let shared = Shared::default();
        let addr = serve("127.0.0.1:0", shared.clone()).unwrap();
        let empty = ask(addr, "GET /current HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(empty.starts_with("HTTP/1.1 200") && empty.contains("\"temp_f\": null"));
        {
            let mut l = shared.lock().unwrap();
            l.readings.insert("temp_f", Value::Float(39.0));
            l.readings.insert("wind_speed_mph", Value::Int(4));
            l.readings.insert("rain_count", Value::Int(73));
            l.rain_today_in = Some(0.0);
            l.battery_ok = Some(true);
            l.last_packet = Some("2026-12-25T19:43:05Z".into());
        }
        let r = ask(addr, "GET /current?x=1 HTTP/1.1\r\n\r\n");
        for part in [
            "\"temp_f\": 39.0", "\"wind_mph\": 4", "\"rain_today_in\": 0.0",
            "\"rain_count\": 73",
            "\"battery_ok\": true", "\"last_packet\": \"2026-12-25T19:43:05Z\"",
        ] {
            assert!(r.contains(part), "{part} missing in {r}");
        }
        assert!(ask(addr, "GET /etc/passwd HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
        assert!(ask(addr, "POST /current HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405"));
        assert!(!ask(addr, "HEAD /current HTTP/1.1\r\n\r\n").contains("temp_f"));
    }

    #[test]
    fn a_silent_client_does_not_block_others_for_long() {
        let addr = serve("127.0.0.1:0", Shared::default()).unwrap();
        let _silent = TcpStream::connect(addr).unwrap();
        let start = Instant::now();
        assert!(ask(addr, "GET / HTTP/1.1\r\n\r\n").contains("200 OK"));
        assert!(start.elapsed() < Duration::from_secs(CLIENT_SECS + 1));
    }
}
