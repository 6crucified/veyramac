// SPDX-License-Identifier: GPL-3.0-only
//! LAN discovery of PlayStation 5 consoles (the unauthenticated "SRCH" query
//! Remote Play clients send to UDP 9302, as implemented by chiaki-ng's
//! lib/src/discovery.c). Also used as a lightweight RTT probe during a
//! session, since the console answers SRCH while streaming.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use crate::clock::host_now;

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredConsole {
    /// IPv4 address.
    pub host: String,
    /// Stable console id (hex).
    pub host_id: String,
    pub name: String,
    pub host_type: String,
    /// 200 = ready, 620 = standby.
    pub is_awake: bool,
    pub system_version: String,
    pub rtt_ms: f64,
    /// Game in the foreground ("running-app-*"; a PS5 does not send these).
    pub running_app_name: Option<String>,
    pub running_app_title_id: Option<String>,
}

pub const PORT: u16 = 9302;
const REQUEST: &str = "SRCH * HTTP/1.1\ndevice-discovery-protocol-version:00030010\n";

/// Parses a discovery response. `None` for anything that is not a console reply.
pub fn parse(text: &str, host: &str, rtt_ms: f64) -> Option<DiscoveredConsole> {
    let mut lines = text.lines().filter(|l| !l.is_empty());
    let status = lines.next()?;
    if !status.starts_with("HTTP/1.1") {
        return None;
    }
    let code = status.split(' ').nth(1).unwrap_or("");
    let mut fields: HashMap<String, String> = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            fields.insert(k.to_lowercase(), v.trim().to_string());
        }
    }
    let non_empty = |k: &str| fields.get(k).filter(|v| !v.is_empty()).cloned();
    Some(DiscoveredConsole {
        host: host.into(),
        host_id: fields.get("host-id")?.clone(),
        name: fields.get("host-name").cloned().unwrap_or("PlayStation".into()),
        host_type: fields.get("host-type").cloned().unwrap_or("?".into()),
        is_awake: code == "200",
        system_version: fields.get("system-version").cloned().unwrap_or_default(),
        rtt_ms,
        running_app_name: non_empty("running-app-name"),
        running_app_title_id: non_empty("running-app-titleid"),
    })
}

/// Broadcasts (or unicasts to `host`) a SRCH and collects replies for `timeout` seconds.
pub fn search(host: Option<&str>, timeout: f64) -> Vec<DiscoveredConsole> {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else { return vec![] };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let target: Ipv4Addr = host.and_then(|h| h.parse().ok()).unwrap_or(Ipv4Addr::BROADCAST);
    let sent = host_now();
    if sock.send_to(REQUEST.as_bytes(), SocketAddr::from((target, PORT))).is_err() {
        return vec![];
    }
    let mut found: HashMap<String, DiscoveredConsole> = HashMap::new();
    let mut buf = [0u8; 2048];
    while host_now() < sent + timeout {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let rtt = (host_now() - sent) * 1000.0;
        if let Some(c) = parse(&String::from_utf8_lossy(&buf[..n]), &from.ip().to_string(), rtt) {
            if !found.contains_key(&c.host_id) {
                found.insert(c.host_id.clone(), c);
                if host.is_some() {
                    break;
                }
            }
        }
    }
    let mut v: Vec<_> = found.into_values().collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}
