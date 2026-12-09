// SPDX-License-Identifier: GPL-3.0-only
//! Secrets in the login Keychain only: Remote Play pairings and the PSN
//! refresh token. Registration keys are never logged or written to files.
//! Service names are the pre-rename ones so existing pairings still load,
//! and the stored JSON matches the Swift app's Codable layout.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password_options, PasswordOptions};
use serde::{Deserialize, Serialize};

pub const REMOTEPLAY_SERVICE: &str = "app.veyra.mac.remoteplay";
pub const PSN_SERVICE: &str = "app.veyra.mac.psn";

mod b64 {
    use super::*;
    pub fn serialize<S: serde::Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(v))
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        B64.decode(s).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedConsole {
    #[serde(rename = "hostID")]
    pub host_id: String,
    pub nickname: String,
    pub last_host: String,
    /// 16 bytes.
    #[serde(with = "b64")]
    pub regist_key: Vec<u8>,
    /// 16 bytes.
    #[serde(with = "b64")]
    pub morning: Vec<u8>,
}

impl PairedConsole {
    pub fn bridge_credentials(&self) -> chiaki_sys::VRPCredentials {
        let mut c = chiaki_sys::VRPCredentials::default();
        for (d, s) in c.regist_key.iter_mut().zip(&self.regist_key) {
            *d = *s as std::ffi::c_char;
        }
        for (d, s) in c.morning.iter_mut().zip(&self.morning) {
            *d = *s;
        }
        c
    }
}

pub fn save_console(c: &PairedConsole) -> Result<(), String> {
    let data = serde_json::to_vec(c).map_err(|e| e.to_string())?;
    let _ = delete_generic_password(REMOTEPLAY_SERVICE, &c.host_id);
    let mut opts = PasswordOptions::new_generic_password(REMOTEPLAY_SERVICE, &c.host_id);
    opts.set_label(&format!("Pixel Remote Play pairing ({})", c.nickname));
    opts.set_access_control_options(security_framework::passwords::AccessControlOptions::empty());
    set_generic_password_options(&data, opts).map_err(|e| e.to_string())
}

/// All pairings. The file-based login keychain rejects returning data with
/// "match all", so accounts are listed first, then each is read.
pub fn all_consoles() -> Vec<PairedConsole> {
    list_accounts(REMOTEPLAY_SERVICE).iter().filter_map(|a| load_console(a)).collect()
}

pub fn load_console(host_id: &str) -> Option<PairedConsole> {
    let data = get_generic_password(REMOTEPLAY_SERVICE, host_id).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn remove_console(host_id: &str) {
    let _ = delete_generic_password(REMOTEPLAY_SERVICE, host_id);
}

fn list_accounts(service: &str) -> Vec<String> {
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit, SearchResult};
    let Ok(results) = ItemSearchOptions::new()
        .class(ItemClass::generic_password())
        .service(service)
        .load_attributes(true)
        .limit(Limit::All)
        .search()
    else {
        return vec![];
    };
    results
        .into_iter()
        .filter_map(|r| match r {
            SearchResult::Dict(_) => r.simplify_dict().and_then(|d| d.get("acct").cloned()),
            _ => None,
        })
        .collect()
}

// ---- PSN refresh token

pub fn psn_refresh_token() -> Option<String> {
    get_generic_password(PSN_SERVICE, "refresh").ok().and_then(|d| String::from_utf8(d).ok())
}

pub fn set_psn_refresh_token(v: Option<&str>) {
    let _ = delete_generic_password(PSN_SERVICE, "refresh");
    if let Some(v) = v {
        let _ = set_generic_password_options(v.as_bytes(), PasswordOptions::new_generic_password(PSN_SERVICE, "refresh"));
    }
}
