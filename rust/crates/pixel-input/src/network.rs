// SPDX-License-Identifier: GPL-3.0-only
//! Looks at how the Mac reaches the console and what could hurt a stream,
//! so the app can tune itself and offer one-click fixes.
//!
//! AWDL (Apple Wireless Direct Link: AirDrop, Handoff, Sidecar, Universal
//! Control) periodically takes the Wi-Fi radio to another channel. Packets
//! stall for tens of milliseconds and arrive in bursts. Turning it off while
//! streaming is the standard remedy; Pixel does it only after the user
//! confirms with the system's own administrator prompt, and restores it.

use std::process::Command;

use objc2_core_wlan::CWWiFiClient;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Ethernet,
    WiFi,
    Other,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetworkReport {
    pub link: Link,
    pub interface: String,
    pub awdl_active: bool,
    pub wifi_rate_mbps: Option<f64>,
}

impl NetworkReport {
    /// Bitrate that keeps damaged frames rare on this link (kbit/s).
    pub fn recommended_bitrate_kbps(&self) -> u32 {
        match self.link {
            Link::Ethernet => 30000,
            Link::WiFi => {
                if self.awdl_active { 15000 } else { 25000 }
            }
            _ => 15000,
        }
    }

    pub fn summary(&self) -> String {
        match self.link {
            Link::Ethernet => "Mac on Ethernet — ideal".into(),
            Link::WiFi if self.awdl_active => "Mac on Wi-Fi, AirDrop/Handoff radio active — may cause glitches".into(),
            Link::WiFi => "Mac on Wi-Fi — optimized".into(),
            _ => format!("Network: {}", self.interface),
        }
    }
}

/// Interface used to reach `host` (e.g. "en0").
pub fn route_interface(host: &str) -> Option<String> {
    let out = Command::new("/sbin/route").args(["-n", "get", host]).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| l.contains("interface:"))
        .and_then(|l| l.split(':').next_back())
        .map(|s| s.trim().to_string())
}

pub fn awdl_active() -> bool {
    unsafe {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut addrs) != 0 {
            return false;
        }
        let mut p = addrs;
        let mut up = false;
        while !p.is_null() {
            let name = std::ffi::CStr::from_ptr((*p).ifa_name).to_string_lossy();
            if name == "awdl0" {
                up = (*p).ifa_flags & libc::IFF_UP as u32 != 0;
                break;
            }
            p = (*p).ifa_next;
        }
        libc::freeifaddrs(addrs);
        up
    }
}

pub fn report(host: &str) -> NetworkReport {
    let iface = route_interface(host).unwrap_or("?".into());
    let (is_wifi, rate) = unsafe {
        let client = CWWiFiClient::sharedWiFiClient();
        let wifi = client.interfaces().and_then(|list| {
            list.iter().find(|i| i.interfaceName().map(|n| n.to_string() == iface).unwrap_or(false))
        });
        (wifi.is_some(), wifi.map(|w| w.transmitRate()))
    };
    let link = if is_wifi {
        Link::WiFi
    } else if iface.starts_with("en") {
        Link::Ethernet
    } else if iface == "?" {
        Link::Unknown
    } else {
        Link::Other
    };
    NetworkReport { link, interface: iface, awdl_active: awdl_active(), wifi_rate_mbps: rate }
}

/// Pauses AWDL until this app quits, with a single administrator prompt: a
/// small root watcher restores it as soon as the process exits (even on a
/// crash). Returns false if the user cancelled the prompt.
pub fn pause_awdl_while_running() -> bool {
    let pid = std::process::id();
    let script = format!(
        "/sbin/ifconfig awdl0 down; /usr/bin/nohup /bin/sh -c 'while /bin/kill -0 {pid} 2>/dev/null; do /bin/sleep 2; done; /sbin/ifconfig awdl0 up' >/dev/null 2>&1 &"
    );
    let src = format!(
        "do shell script \"{script}\" with administrator privileges with prompt \"Pixel will pause AirDrop and Handoff while it is open, for smoother streaming. They come back automatically when you quit Pixel.\""
    );
    Command::new("/usr/bin/osascript").args(["-e", &src]).status().map(|s| s.success()).unwrap_or(false)
}
