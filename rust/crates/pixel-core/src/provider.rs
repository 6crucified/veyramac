// SPDX-License-Identifier: GPL-3.0-only
//! Provider state, endpoints and diagnostics shared by all input backends.

use crate::frame::SourceKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderState {
    Idle,
    Connecting(String),
    Running,
    /// Transient: device unplugged, network loss; provider retries.
    Interrupted(String),
    /// Needs user action.
    Failed(String),
}

impl Default for ProviderState {
    fn default() -> Self {
        ProviderState::Idle
    }
}

impl ProviderState {
    pub fn label(&self) -> String {
        match self {
            ProviderState::Idle => "Idle".into(),
            ProviderState::Connecting(s) => format!("Connecting: {s}"),
            ProviderState::Running => "Running".into(),
            ProviderState::Interrupted(s) => format!("Interrupted: {s}"),
            ProviderState::Failed(s) => format!("Failed: {s}"),
        }
    }
}

/// Selectable input endpoint (a capture device, a paired console, a file).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InputEndpoint {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub kind: SourceKind,
}

/// Per-source diagnostics. Network fields are populated by Remote Play only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceDiagnostics {
    pub frames_received: u64,
    pub frames_dropped_by_source: u64,
    pub errors: Vec<String>,
    pub decode_latency_ms: Option<f64>,
    pub network_rtt_ms: Option<f64>,
    pub packet_loss_percent: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub bitrate_mbps: Option<f64>,
    pub codec: Option<String>,
    /// Times a damaged stream picture was hidden (held the last good one).
    pub stream_damage: u64,
    /// Game the console reports as running (Remote Play discovery), if any.
    pub running_app_name: Option<String>,
    pub running_app_title_id: Option<String>,
}

impl SourceDiagnostics {
    pub fn record_error(&mut self, error: impl Into<String>) {
        self.errors.push(error.into());
        if self.errors.len() > 20 {
            let extra = self.errors.len() - 20;
            self.errors.drain(..extra);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError(pub String);

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProviderError {}
