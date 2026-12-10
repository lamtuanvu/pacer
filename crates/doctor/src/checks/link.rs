//! Link latency: cached HTTP reads of the snapshot, measured on the loopback only.
use crate::{env::DoctorEnv, model::Check, registry::DoctorCheck};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

pub struct LinkLatency;

const NAME: &str = "Link latency";
const SAMPLES: usize = 3;

fn get_snapshot(port: u16, token: &str) -> Result<f64, String> {
    let timeout = Duration::from_secs(5);
    let started = Instant::now();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let request = format!(
        "GET /v3/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut body = Vec::new();
    stream.read_to_end(&mut body).map_err(|e| e.to_string())?;
    let head = String::from_utf8_lossy(&body[..body.len().min(32)]).into_owned();
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!("HTTP {status}"));
    }
    Ok(started.elapsed().as_secs_f64() * 1000.0)
}

impl DoctorCheck for LinkLatency {
    fn id(&self) -> &'static str {
        NAME
    }

    fn bound(&self) -> Duration {
        Duration::from_secs(20)
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check> {
        let token = std::fs::read_to_string(env.ctx.pacer_home.join("token"))
            .map(|t| t.trim().to_owned())
            .unwrap_or_default();
        if token.is_empty() {
            return vec![Check::info(NAME, "serve is not configured")];
        }
        let port: u16 = env
            .ctx
            .env
            .get("PACER_PORT")
            .and_then(|p| p.parse().ok())
            .unwrap_or(4317);
        let mut max = 0.0_f64;
        for _ in 0..SAMPLES {
            match get_snapshot(port, &token) {
                Ok(ms) => max = max.max(ms),
                Err(error) => {
                    return vec![Check::warn(NAME, format!("serve unavailable: {error}"))];
                }
            }
        }
        vec![if max < 50.0 {
            Check::ok(
                NAME,
                format!("/v3/snapshot max {max:.1} ms across 3 requests (target < 50 ms)"),
            )
        } else {
            Check::warn(
                NAME,
                format!("/v3/snapshot max {max:.1} ms across 3 requests (target < 50 ms)"),
            )
        }]
    }
}
