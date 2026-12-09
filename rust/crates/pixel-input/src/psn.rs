// SPDX-License-Identifier: GPL-3.0-only
//! PlayStation Network web services the app uses, all with the signed-in
//! account's own data:
//!
//! * presence: "what is this account playing" (a PS5 does not name the
//!   running game in discovery, a capture card carries only pictures);
//! * account id lookup for Remote Play pairing (flow adapted from chiaki-ng
//!   gui/src/psnaccountid.cpp, commit 0e169501, AGPL-3.0-only + OpenSSL exception);
//! * library: purchases + play history, merged (endpoints as used by PSNAWP);
//! * game details (Store catalog concept) and trophies;
//! * cloud console commands (launch a game, wake, rest), as documented by the
//!   community (hudsonbrendon/ha-playstation REVERSE_ENGINEERING.md).
//!
//! Sign-in uses the PlayStation App's public OAuth client (as psn-api / PSNAWP
//! do); the refresh token lives only in the login Keychain.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value, json};

use crate::catalog::normalize_name;
use crate::keychain;

pub type PsnResult<T> = Result<T, String>;

// ---- HTTP

pub(crate) struct Resp {
    pub status: u16,
    pub body: Vec<u8>,
    pub location: Option<String>,
}

impl Resp {
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

pub(crate) fn http(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<(&str, Vec<u8>)>,
    follow_redirects: bool,
    timeout: u64,
) -> PsnResult<Resp> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(if follow_redirects { 10 } else { 0 })
        .max_redirects_will_error(false)
        .timeout_global(Some(Duration::from_secs(timeout)))
        .build()
        .into();
    let mut req = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
    let result = match body {
        Some((ct, b)) => agent.run(req.header("Content-Type", ct).body(b).map_err(|e| e.to_string())?),
        None => agent.run(req.body(()).map_err(|e| e.to_string())?),
    };
    let mut resp = result.map_err(|e| format!("request to {host} failed: {e}"))?;
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(String::from);
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_vec().unwrap_or_default();
    Ok(Resp { status, body, location })
}

fn form(items: &[(&str, &str)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(items).finish().into_bytes()
}

fn with_query(base: &str, items: &[(&str, &str)]) -> String {
    let mut u = url::Url::parse(base).expect("url");
    u.query_pairs_mut().extend_pairs(items);
    u.to_string()
}

fn query_value(url: &str, key: &str) -> Option<String> {
    url::Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

// ---- presence & tokens

const CLIENT_ID: &str = "09515159-7237-4370-9b40-3806e67c0891";
const BASIC_AUTH: &str = "Basic MDk1MTUxNTktNzIzNy00MzcwLTliNDAtMzgwNmU2N2MwODkxOnVjUGprYTV0bnRCMktxc1A=";
const REDIRECT_SCHEME: &str = "com.scee.psxandroid.scecompcall";
const REDIRECT: &str = "com.scee.psxandroid.scecompcall://redirect";
const SCOPE: &str = "psn:mobile.v2.core psn:clientapp";
const TOKEN_URL: &str = "https://ca.account.sony.com/api/authz/v3/oauth/token";
const PRESENCE_URL: &str = "https://m.np.playstation.com/api/userProfile/v1/internal/users/me/basicPresences?type=primary";

#[derive(Clone, Debug, PartialEq)]
pub struct PresenceGame {
    /// PPSA01547
    pub title_id: String,
    pub name: String,
    pub icon_url: Option<String>,
}

/// Sony sign-in page; watch for a navigation to `REDIRECT_SCHEME`.
pub fn login_url() -> String {
    with_query(
        "https://ca.account.sony.com/api/authz/v3/oauth/authorize",
        &[
            ("access_type", "offline"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            ("scope", SCOPE),
        ],
    )
}

/// Where an already signed-in web session reads its SSO token ({"npsso": "…"}).
pub const SSO_COOKIE_URL: &str = "https://ca.account.sony.com/api/v1/ssocookie";

pub fn is_redirect(url: &str) -> bool {
    url.starts_with(&format!("{REDIRECT_SCHEME}:"))
}

pub fn code_from_redirect(url: &str) -> Option<String> {
    if !is_redirect(url) {
        return None;
    }
    query_value(&url.replacen(REDIRECT_SCHEME, "https", 1), "code")
}

static TOKEN: Mutex<Option<(String, f64)>> = Mutex::new(None);

fn now_epoch() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// True when an account is linked (a refresh token is stored).
pub fn is_linked() -> bool {
    keychain::psn_refresh_token().is_some()
}

pub fn unlink() {
    keychain::set_psn_refresh_token(None);
    *TOKEN.lock().unwrap() = None;
}

/// Links with an `npsso` SSO token: asks the authorize endpoint for a code
/// (the cookie signs the request in) and trades it for tokens. The cookie is
/// sent as-is and redirects are not followed: the 302's Location carries the code.
pub fn link_npsso(npsso: &str) -> PsnResult<()> {
    let cookie = format!("npsso={}", npsso.trim());
    let r = http("GET", &login_url(), &[("Cookie", &cookie)], None, false, 20)
        .map_err(|e| format!("Sony sign-in request failed: {e}"))?;
    let loc = r.location.unwrap_or_default();
    let code = if is_redirect(&loc) { code_from_redirect(&loc) } else { query_value(&loc, "code") };
    let Some(code) = code else {
        if loc.contains("signin") || loc.contains("my.account.sony.com") {
            return Err("Sony did not accept that npsso (it asks to sign in again). Copy a fresh one right after signing in.".into());
        }
        return Err(format!("Sony did not return a sign-in code (HTTP {}).", r.status));
    };
    link_code(&code)
}

/// Trades the sign-in code for tokens and stores them.
pub fn link_code(code: &str) -> PsnResult<()> {
    token(&[("code", code), ("redirect_uri", REDIRECT), ("grant_type", "authorization_code"), ("token_format", "jwt")])
}

fn token(items: &[(&str, &str)]) -> PsnResult<()> {
    let r = http("POST", TOKEN_URL, &[("Authorization", BASIC_AUTH)], Some(("application/x-www-form-urlencoded", form(items))), true, 15)?;
    let j = r.json().unwrap_or(Value::Null);
    let Some(access) = j["access_token"].as_str().filter(|_| r.status == 200) else {
        if r.status == 400 || r.status == 401 {
            unlink(); // refresh token expired (about two months)
        }
        return Err(format!("Sony sign-in failed (HTTP {})", r.status));
    };
    let expires = now_epoch() + j["expires_in"].as_f64().unwrap_or(3600.0);
    *TOKEN.lock().unwrap() = Some((access.into(), expires));
    if let Some(rt) = j["refresh_token"].as_str() {
        keychain::set_psn_refresh_token(Some(rt));
    }
    Ok(())
}

pub fn access_token() -> PsnResult<String> {
    if let Some((t, exp)) = TOKEN.lock().unwrap().clone() {
        if exp > now_epoch() + 60.0 {
            return Ok(t);
        }
    }
    let refresh = keychain::psn_refresh_token().ok_or("PSN not linked")?;
    token(&[("refresh_token", &refresh), ("grant_type", "refresh_token"), ("scope", SCOPE), ("token_format", "jwt")])?;
    TOKEN.lock().unwrap().clone().map(|t| t.0).ok_or_else(|| "PSN sign-in expired; link again".into())
}

/// The game the linked account is playing on PS5/PS4, None when none (or offline).
pub fn current_game() -> PsnResult<Option<PresenceGame>> {
    let access = access_token()?;
    let r = http("GET", PRESENCE_URL, &[("Authorization", &format!("Bearer {access}"))], None, true, 10)?;
    if r.status == 401 {
        *TOKEN.lock().unwrap() = None; // token revoked: refresh next time
    }
    let root = r.json().filter(|_| r.status == 200).ok_or(format!("PSN presence unavailable (HTTP {})", r.status))?;
    let p = &root["basicPresence"];
    if p.is_null() {
        return Err(format!("PSN presence unavailable (HTTP {})", r.status));
    }
    let Some(g) = p["gameTitleInfoList"].as_array().and_then(|l| l.first()) else { return Ok(None) };
    let (Some(np), Some(name)) = (g["npTitleId"].as_str(), g["titleName"].as_str()) else { return Ok(None) };
    Ok(Some(PresenceGame {
        title_id: np.chars().take(9).collect(),
        name: name.into(),
        icon_url: g["conceptIconUrl"].as_str().or(g["npTitleIconUrl"].as_str()).map(String::from),
    }))
}

/// Authorized GET returning JSON. With PIXEL_DUMP_PSN=<dir>, also writes the raw reply there.
pub(crate) fn get_json(url: &str, what: &str) -> PsnResult<Value> {
    let access = access_token()?;
    let r = http("GET", url, &[("Authorization", &format!("Bearer {access}"))], None, true, 20)?;
    if let Ok(dir) = std::env::var("PIXEL_DUMP_PSN") {
        let mut h: u32 = 2166136261;
        for b in url.bytes() {
            h = (h ^ b as u32).wrapping_mul(16777619);
        }
        let _ = std::fs::write(format!("{dir}/{}-{h}.json", what.replace(' ', "-")), &r.body);
    }
    r.json().filter(|_| (200..300).contains(&r.status)).ok_or(format!("PSN {what} unavailable (HTTP {})", r.status))
}

// ---- account id lookup (Remote Play pairing)

pub mod account {
    use super::*;

    const CLIENT_ID: &str = "ba495a24-818c-472b-b12d-ff231c1b5745";
    const CLIENT_SECRET: &str = "mvaiZkRsAsI1IBkY";
    const SCOPE: &str = "psn:clientapp referenceDataService:countryConfig.read pushNotification:webSocket.desktop.connect sessionManager:remotePlaySession.system.update";
    pub const REDIRECT_HOST: &str = "remoteplay.dl.playstation.net";
    const REDIRECT: &str = "https://remoteplay.dl.playstation.net/remoteplay/redirect";
    const TOKEN_URL: &str = "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/token";

    pub fn login_url() -> String {
        with_query(
            "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize",
            &[
                ("service_entity", "urn:service-entity:psn"),
                ("response_type", "code"),
                ("client_id", CLIENT_ID),
                ("redirect_uri", REDIRECT),
                ("scope", SCOPE),
                ("request_locale", "en_US"),
                ("ui", "pr"),
                ("service_logo", "ps"),
                ("layout_type", "popup"),
                ("smcid", "remoteplay"),
                ("prompt", "always"),
                ("PlatformPrivacyWs1", "minimal"),
            ],
        )
    }

    pub fn code_from_redirect(url: &str) -> Option<String> {
        let u = url::Url::parse(url).ok()?;
        if u.host_str() != Some(REDIRECT_HOST) {
            return None;
        }
        query_value(url, "code")
    }

    /// 8-byte little-endian base64 form used by Remote Play registration.
    pub fn account_id_from_user_id(id: u64) -> String {
        base64::engine::general_purpose::STANDARD.encode(id.to_le_bytes())
    }

    /// Exchanges the code and returns the base64 account id.
    pub fn account_id(code: &str) -> PsnResult<String> {
        let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{CLIENT_ID}:{CLIENT_SECRET}")));
        let body = form(&[("grant_type", "authorization_code"), ("code", code), ("scope", SCOPE), ("redirect_uri", REDIRECT)]);
        let r = http("POST", TOKEN_URL, &[("Authorization", &auth)], Some(("application/x-www-form-urlencoded", body)), true, 20)?;
        let token = r
            .json()
            .filter(|_| r.status == 200)
            .and_then(|j| j["access_token"].as_str().map(String::from))
            .ok_or(format!("Sony sign-in did not return a token (HTTP {}). Try again.", r.status))?;
        let r2 = http("GET", &format!("{TOKEN_URL}/{token}"), &[("Authorization", &auth)], None, true, 20)?;
        let j = r2.json().filter(|_| r2.status == 200).ok_or(format!("Could not read account info from Sony (HTTP {}).", r2.status))?;
        let id = j["user_id"].as_str().and_then(|s| s.parse().ok()).or(j["user_id"].as_u64()).ok_or("Sony's reply had no user id.")?;
        Ok(account_id_from_user_id(id))
    }
}

// ---- cloud console commands

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledTitle {
    /// What launchTitle wants (PPSA01547_00 or PPSA01547).
    pub title_id: String,
    pub name: String,
}

impl InstalledTitle {
    pub fn base_id(&self) -> String {
        self.title_id.chars().take(9).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CloudConsole {
    pub duid: String,
    pub name: String,
    pub installed: Vec<InstalledTitle>,
}

pub mod cloud {
    use super::*;
    const BASE: &str = "https://m.np.playstation.com/api/cloudAssistedNavigation/v2/users/me";

    /// The account's PS5 consoles and what is installed on them.
    pub fn consoles() -> PsnResult<Vec<CloudConsole>> {
        let j = request(&with_query(&format!("{BASE}/clients"), &[("platform", "PS5"), ("includeFields", "device,systemData")]), "GET", None)?;
        Ok(j["clients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let duid = c["duid"].as_str()?;
                let titles = c["systemData"]["installedTitles"]["titles"].as_array().cloned().unwrap_or_default();
                Some(CloudConsole {
                    duid: duid.into(),
                    name: c["device"]["name"].as_str().unwrap_or("PS5").into(),
                    installed: titles
                        .iter()
                        .filter_map(|t| {
                            let id = t["titleId"].as_str().or(t["npTitleId"].as_str())?;
                            Some(InstalledTitle { title_id: id.into(), name: t["comment"].as_str().unwrap_or(id).into() })
                        })
                        .collect(),
                })
            })
            .collect())
    }

    /// Starts an installed game. Wakes the console from rest mode first.
    pub fn launch(title_id: &str, duid: &str) -> PsnResult<()> {
        command(duid, "launchTitle", Some(json!({"titleIds": [title_id]})))
    }
    pub fn wake(duid: &str) -> PsnResult<()> {
        command(duid, "enterWorkingMode", None)
    }
    pub fn rest(duid: &str) -> PsnResult<()> {
        command(duid, "enterRestMode", None)
    }

    fn command(duid: &str, kind: &str, parameters: Option<Value>) -> PsnResult<()> {
        let mut detail = json!({"platform": "PS5", "duid": duid, "commandType": kind});
        if let Some(p) = parameters {
            detail["parameters"] = p;
        }
        request(&format!("{BASE}/commands"), "POST", Some(json!({"commandDetail": detail}))).map(|_| ())
    }

    fn request(url: &str, method: &str, body: Option<Value>) -> PsnResult<Value> {
        let bearer = format!("Bearer {}", access_token()?);
        let r = http(method, url, &[("Authorization", &bearer)], body.map(|b| ("application/json", b.to_string().into_bytes())), true, 20)?;
        if !(200..300).contains(&r.status) {
            let msg = r.json().and_then(|j| j["error"]["message"].as_str().map(String::from));
            return Err(format!("PSN refused the console command (HTTP {}){}", r.status, msg.map(|m| format!(": {m}")).unwrap_or_default()));
        }
        Ok(r.json().unwrap_or(Value::Object(Map::new())))
    }
}

// ---- library

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    Ps5,
    Ps4,
}

impl Platform {
    pub fn label(self) -> &'static str {
        match self {
            Platform::Ps5 => "PS5",
            Platform::Ps4 => "PS4",
        }
    }
}

/// Times are Unix seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedGame {
    /// PPSA01547 / CUSA01234 (no _00 suffix).
    pub title_id: String,
    pub name: String,
    pub platform: Platform,
    pub image_url: Option<String>,
    /// Bought or claimed (false: only known from play history, e.g. a disc).
    pub purchased: bool,
    pub purchase_date: Option<f64>,
    /// Claimed through a subscription (PS Plus).
    pub via_subscription: bool,
    pub first_played: Option<f64>,
    pub last_played: Option<f64>,
    pub play_count: Option<i64>,
    /// Seconds.
    pub play_time: Option<f64>,
}

impl OwnedGame {
    fn new(title_id: String, name: String, platform: Platform) -> Self {
        Self {
            title_id,
            name,
            platform,
            image_url: None,
            purchased: false,
            purchase_date: None,
            via_subscription: false,
            first_played: None,
            last_played: None,
            play_count: None,
            play_time: None,
        }
    }
}

pub mod library {
    use super::*;
    const ENTITLEMENTS: &str = "https://m.np.playstation.com/api/entitlement/v2/users/me/internal/entitlements";
    const PLAYED: &str = "https://m.np.playstation.com/api/gamelist/v2/users/me/titles";

    /// Everything the account owns or has played, most recently played first,
    /// then by name. Fails only when both lists fail.
    pub fn games() -> PsnResult<Vec<OwnedGame>> {
        let bought = std::thread::spawn(purchased);
        let played = played_titles();
        let bought = bought.join().unwrap_or(Err("thread".into()));
        match (bought, played) {
            (Err(e), Err(_)) => Err(e),
            (b, p) => Ok(merge(b.unwrap_or_default(), p.unwrap_or_default())),
        }
    }

    pub fn purchased() -> PsnResult<Vec<OwnedGame>> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        loop {
            let off = offset.to_string();
            let url = with_query(
                ENTITLEMENTS,
                &[
                    ("entitlementType", "1,2,3,4,5"),
                    ("fields", "titleMeta,gameMeta,conceptMeta,rewardMeta"),
                    ("gameMetaPackageType", "PSGD,PS4GD"),
                    ("limit", "200"),
                    ("offset", &off),
                ],
            );
            let j = get_json(&url, "purchases")?;
            let list = j["entitlements"].as_array().cloned().unwrap_or_default();
            out.extend(parse_entitlements(&list));
            offset += list.len();
            let total = j["totalResults"].as_u64().unwrap_or(0) as usize;
            if list.is_empty() || offset >= total || offset >= 5000 {
                break;
            }
        }
        Ok(out)
    }

    pub fn played_titles() -> PsnResult<Vec<OwnedGame>> {
        let mut out = Vec::new();
        let mut offset = 0u64;
        loop {
            let off = offset.to_string();
            let url = with_query(PLAYED, &[("categories", "ps4_game,ps5_native_game"), ("limit", "200"), ("offset", &off)]);
            let j = get_json(&url, "play history")?;
            out.extend(parse_played(j["titles"].as_array().map(Vec::as_slice).unwrap_or(&[])));
            match j["nextOffset"].as_u64() {
                Some(n) if n > offset && n < 5000 => offset = n,
                _ => break,
            }
        }
        Ok(out)
    }

    /// Base title id ("PPSA01547_00" -> "PPSA01547"), None for anything not a PS4/PS5 game.
    pub fn base_title_id(s: Option<&str>) -> Option<String> {
        let s = s?;
        let ok = (s.starts_with("PPSA") || s.starts_with("CUSA"))
            && s.len() >= 9
            && s[4..9].bytes().all(|b| b.is_ascii_digit());
        ok.then(|| s[..9].to_string())
    }

    pub fn parse_entitlements(list: &[Value]) -> Vec<OwnedGame> {
        list.iter()
            .filter_map(|e| {
                if e["activeFlag"].as_bool() == Some(false) {
                    return None; // expired (PS Plus ended, refunded)
                }
                let (t, g, c) = (&e["titleMeta"], &e["gameMeta"], &e["conceptMeta"]);
                let id = base_title_id(t["titleId"].as_str())?;
                let name = t["name"].as_str().or(g["name"].as_str()).or(c["name"].as_str()).unwrap_or(&id).trim().to_string();
                let image = t["imageUrl"].as_str().or(g["iconUrl"].as_str()).or(c["iconUrl"].as_str());
                let platform = if id.starts_with("PPSA") { Platform::Ps5 } else { Platform::Ps4 };
                let mut o = OwnedGame::new(id, name, platform);
                o.image_url = image.map(String::from);
                o.purchased = true;
                o.purchase_date = iso_date(&e["activeDate"]);
                // rewardServiceType: 0 = bought; anything else = a subscription reward (PS Plus).
                let reward = &e["rewardMeta"]["rewardServiceType"];
                let rewarded = reward.as_i64().map(|v| v != 0).or(reward.as_str().map(|s| !s.is_empty() && s != "0" && s != "NONE")).unwrap_or(false);
                o.via_subscription = e["isSubscription"].as_bool() == Some(true) || rewarded;
                Some(o)
            })
            .collect()
    }

    pub fn parse_played(list: &[Value]) -> Vec<OwnedGame> {
        list.iter()
            .filter_map(|t| {
                let id = base_title_id(t["titleId"].as_str())?;
                let name = t["name"].as_str()?.trim().to_string();
                let platform = match t["category"].as_str() {
                    Some("ps4_game") => Platform::Ps4,
                    Some("ps5_native_game") => Platform::Ps5,
                    _ if id.starts_with("PPSA") => Platform::Ps5,
                    _ => Platform::Ps4,
                };
                let mut o = OwnedGame::new(id, name, platform);
                o.image_url = t["imageUrl"].as_str().map(String::from);
                o.last_played = iso_date(&t["lastPlayedDateTime"]);
                o.first_played = iso_date(&t["firstPlayedDateTime"]);
                o.play_count = t["playCount"].as_i64();
                o.play_time = duration(t["playDuration"].as_str());
                Some(o)
            })
            .collect()
    }

    /// ISO 8601 duration as PSN writes it ("PT243H18M48S", "P1DT2H") -> seconds.
    pub fn duration(s: Option<&str>) -> Option<f64> {
        let s = s?.strip_prefix('P')?;
        let (mut total, mut num, mut in_time) = (0.0, String::new(), false);
        for ch in s.chars() {
            match ch {
                'T' => in_time = true,
                '0'..='9' | '.' => num.push(ch),
                _ => {
                    let v: f64 = num.parse().unwrap_or(0.0);
                    num.clear();
                    match (ch, in_time) {
                        ('D', false) => total += v * 86400.0,
                        ('H', true) => total += v * 3600.0,
                        ('M', true) => total += v * 60.0,
                        ('S', true) => total += v,
                        _ => {}
                    }
                }
            }
        }
        Some(total)
    }

    /// One entry per game: purchases and play history joined by title id; a
    /// game owned on both PS4 and PS5 (same name) shows once, as PS5.
    pub fn merge(purchased: Vec<OwnedGame>, played: Vec<OwnedGame>) -> Vec<OwnedGame> {
        let mut by_id: HashMap<String, OwnedGame> = HashMap::new();
        for g in purchased {
            by_id.entry(g.title_id.clone()).or_insert(g);
        }
        for p in played {
            match by_id.get_mut(&p.title_id) {
                Some(g) => {
                    g.last_played = p.last_played;
                    g.play_count = p.play_count;
                    g.play_time = p.play_time;
                    g.first_played = p.first_played;
                    if g.image_url.is_none() {
                        g.image_url = p.image_url;
                    }
                }
                None => {
                    by_id.insert(p.title_id.clone(), p);
                }
            }
        }
        let mut by_name: HashMap<String, OwnedGame> = HashMap::new();
        let mut ids: Vec<_> = by_id.into_values().collect();
        ids.sort_by(|a, b| a.title_id.cmp(&b.title_id));
        for g in ids {
            // "Grand Theft Auto V (PS5™)" and "(PS4™)" are one game.
            let k = normalize_name(&g.name).replace(" ps5 ", " ").replace(" ps4 ", " ");
            let Some(other) = by_name.remove(&k) else {
                by_name.insert(k, g);
                continue;
            };
            let lp = |x: &OwnedGame| x.last_played.unwrap_or(f64::MIN);
            let keep_g = if g.platform == Platform::Ps5 && other.platform == Platform::Ps4 {
                true
            } else if other.platform == Platform::Ps5 && g.platform == Platform::Ps4 {
                false
            } else {
                lp(&g) > lp(&other)
            };
            let (mut keep, drop) = if keep_g { (g, other) } else { (other, g) };
            keep.purchased |= drop.purchased;
            keep.play_time = match (keep.play_time, drop.play_time) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
            };
            keep.play_count = match (keep.play_count, drop.play_count) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
            };
            if lp(&drop) > lp(&keep) {
                keep.last_played = drop.last_played;
            }
            if let Some(f) = drop.first_played {
                if f < keep.first_played.unwrap_or(f64::MAX) {
                    keep.first_played = Some(f);
                }
            }
            if keep.purchase_date.is_none() {
                keep.purchase_date = drop.purchase_date;
            }
            by_name.insert(k, keep);
        }
        let mut out: Vec<_> = by_name.into_values().collect();
        out.sort_by(|a, b| match (a.last_played, b.last_played) {
            (Some(x), Some(y)) if x != y => y.total_cmp(&x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        });
        out
    }
}

/// PSN timestamps ("2023-05-01T12:34:56.789Z", with or without fraction or
/// offset) -> Unix seconds.
pub fn iso_date(v: &Value) -> Option<f64> {
    parse_iso(v.as_str()?)
}

pub fn parse_iso(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (mut h, mut mi, mut sec, mut frac, mut off) = (0, 0, 0, 0.0, 0i64);
    if b.len() >= 19 && (b[10] == b'T' || b[10] == b' ') {
        h = num(11..13)?;
        mi = num(14..16)?;
        sec = num(17..19)?;
        let mut i = 19;
        if i < b.len() && b[i] == b'.' {
            let st = i + 1;
            i = st;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            frac = format!("0.{}", &s[st..i]).parse().unwrap_or(0.0);
        }
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') && b.len() >= i + 6 {
            let sign = if b[i] == b'-' { -1 } else { 1 };
            off = sign * (num(i + 1..i + 3)? * 3600 + num(i + 4..i + 6)? * 60);
        }
    }
    // days from civil (Howard Hinnant)
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + sec - off) as f64 + frac)
}

// ---- game details & trophies

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameDetails {
    pub name: Option<String>,
    pub publisher: Option<String>,
    pub release_date: Option<f64>,
    pub genres: Vec<String>,
    /// Plain text (the Store sends HTML).
    pub description: Option<String>,
    /// The Store's one-line pitch (its SHORT description), plain text.
    pub short_description: Option<String>,
    pub minimum_age: Option<i64>,
    /// "PEGI 18", "ESRB Mature 17+"…
    pub rating: Option<String>,
    pub rating_descriptors: Vec<String>,
    pub features: Vec<String>,
    /// Artwork by Store role (MASTER, GAMEHUB_COVER_ART, LOGO, …).
    pub images: HashMap<String, String>,
    pub screenshots: Vec<String>,
    pub concept_id: Option<String>,
    pub stars: Option<f64>,
    pub ratings_count: Option<i64>,
    pub edition: Option<String>,
    pub price: Option<String>,
    pub sub_genres: Vec<String>,
    pub accessibility: Vec<String>,
    pub video_count: usize,
}

impl GameDetails {
    pub fn hero_url(&self) -> Option<String> {
        ["GAMEHUB_COVER_ART", "BACKGROUND_LAYER_ART", "BACKGROUND", "FOUR_BY_THREE_BANNER", "MASTER"]
            .iter()
            .find_map(|k| self.images.get(*k).cloned())
            .or_else(|| self.screenshots.first().cloned())
    }
    pub fn logo_url(&self) -> Option<String> {
        self.images.get("LOGO").cloned()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RareTrophy {
    pub name: String,
    pub detail: Option<String>,
    /// bronze/silver/gold/platinum
    pub grade: String,
    /// % of players
    pub earned_rate: Option<f64>,
    pub earned: bool,
    pub icon_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrophyProgress {
    pub progress: i64,
    pub earned: HashMap<String, i64>,
    pub defined: HashMap<String, i64>,
    pub last_updated: Option<f64>,
    pub rarest: Vec<RareTrophy>,
}

impl TrophyProgress {
    pub fn earned_total(&self) -> i64 {
        self.earned.values().sum()
    }
    pub fn defined_total(&self) -> i64 {
        self.defined.values().sum()
    }
}

pub mod game_info {
    use super::*;
    const CATALOG: &str = "https://m.np.playstation.com/api/catalog/v2/titles/";
    const TROPHIES: &str = "https://m.np.playstation.com/api/trophy/v1/users/me/titles/trophyTitles";

    /// A region whose Store sells in that language.
    fn home_region(lang: &str) -> Option<&'static str> {
        Some(match lang {
            "fr" => "FR",
            "de" => "DE",
            "es" => "ES",
            "it" => "IT",
            "nl" => "NL",
            "pt" => "PT",
            "ja" => "JP",
            "ko" => "KR",
            "pl" => "PL",
            "ru" => "RU",
            "sv" => "SE",
            "da" => "DK",
            "fi" => "FI",
            "nb" => "NO",
            "tr" => "TR",
            "zh" => "HK",
            "en" => "US",
            _ => return None,
        })
    }

    fn mac_locale() -> (String, String) {
        let l = objc2_foundation::NSLocale::currentLocale();
        let region = l.countryCode().map(|s| s.to_string()).unwrap_or("US".into());
        let lang = l.languageCode().to_string();
        (region, lang)
    }

    /// Store details in the Mac's language where the Store has it, else US English.
    /// (A pair the Store doesn't sell in, like French in the US, is an error reply.)
    pub fn details(title_id: &str) -> PsnResult<GameDetails> {
        let (region, lang) = mac_locale();
        let mut tries: Vec<(String, String)> = vec![(region.clone(), format!("{lang}-{region}"))];
        if let Some(home) = home_region(&lang).filter(|h| *h != region) {
            tries.push((home.into(), format!("{lang}-{home}")));
        }
        tries.push(("US".into(), "en-US".into()));
        tries.dedup();
        let mut last = format!("PSN has no Store details for {title_id}");
        for (country, language) in tries {
            let url = with_query(&format!("{CATALOG}{title_id}_00/concepts"), &[("age", "99"), ("country", &country), ("language", &language)]);
            match get_json(&url, "game details") {
                Ok(j) => {
                    let c = j.as_array().and_then(|a| a.first().cloned()).unwrap_or(j);
                    if c.get("errorCode").is_none() && c.get("name").is_some() {
                        return Ok(parse_concept(&c));
                    }
                    last = format!("PSN has no Store details for {title_id} in {language}");
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// The account's trophies for a game; None when it has none.
    pub fn trophies(title_id: &str) -> PsnResult<Option<TrophyProgress>> {
        let id = format!("{title_id}_00");
        let j = get_json(&with_query(TROPHIES, &[("npTitleIds", &id)]), "trophies")?;
        Ok(parse_trophies(&j))
    }

    pub fn parse_trophies(j: &Value) -> Option<TrophyProgress> {
        let t = j["titles"].as_array()?.iter().flat_map(|x| x["trophyTitles"].as_array().cloned().unwrap_or_default()).next()?;
        let set = |v: &Value| -> HashMap<String, i64> {
            v.as_object().map(|o| o.iter().filter_map(|(k, n)| n.as_i64().map(|n| (k.clone(), n))).collect()).unwrap_or_default()
        };
        let rarest = t["rarestTrophies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                Some(RareTrophy {
                    name: r["trophyName"].as_str()?.into(),
                    detail: r["trophyDetail"].as_str().map(String::from),
                    grade: r["trophyType"].as_str().unwrap_or("bronze").into(),
                    earned_rate: r["trophyEarnedRate"].as_str().and_then(|s| s.parse().ok()).or(r["trophyEarnedRate"].as_f64()),
                    earned: r["earned"].as_bool().unwrap_or(false),
                    icon_url: r["trophyIconUrl"].as_str().map(String::from),
                })
            })
            .collect();
        Some(TrophyProgress {
            progress: t["progress"].as_i64().unwrap_or(0),
            earned: set(&t["earnedTrophies"]),
            defined: set(&t["definedTrophies"]),
            last_updated: iso_date(&t["lastUpdatedDateTime"]),
            rarest,
        })
    }

    pub fn string(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            Value::Object(o) => string(o.get("value").or(o.get("name")).or(o.get("text")).unwrap_or(&Value::Null)),
            _ => None,
        }
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array().map(|a| a.iter().filter_map(string).collect()).unwrap_or_default()
    }

    /// "ACTION_ADVENTURE" -> "Action Adventure".
    pub fn readable(code: &str) -> String {
        if code != code.to_uppercase() || !code.chars().any(char::is_alphabetic) {
            return code.into();
        }
        code.replace('_', " ")
            .to_lowercase()
            .split(' ')
            .map(|w| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Store HTML -> plain text with line breaks kept.
    pub fn plain_text(html: &str) -> String {
        let re = |p: &str| regex::Regex::new(p).unwrap();
        let mut s = re(r"(?i)<br\s*/?>").replace_all(html, "\n").into_owned();
        s = re(r"(?i)</p>|</li>").replace_all(&s, "\n").into_owned();
        s = re(r"(?i)<li[^>]*>").replace_all(&s, "• ").into_owned();
        s = re(r"<[^>]+>").replace_all(&s, "").into_owned();
        for (e, c) in [
            ("&amp;", "&"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&apos;", "'"),
            ("&nbsp;", " "),
            ("&rsquo;", "’"),
            ("&lsquo;", "‘"),
            ("&rdquo;", "”"),
            ("&ldquo;", "“"),
            ("&mdash;", "—"),
            ("&ndash;", "–"),
            ("&hellip;", "…"),
            ("&reg;", "®"),
            ("&trade;", "™"),
            ("&copy;", "©"),
        ] {
            s = s.replace(e, c);
        }
        re(r"\n{3,}").replace_all(&s, "\n\n").trim().to_string()
    }

    /// First sentence of a text (up to the first ". ", "! ", "? " or line break).
    pub fn first_sentence(s: &str) -> String {
        let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s);
        match regex::Regex::new(r"[.!?](\s|$)").unwrap().find(line) {
            Some(m) => line[..m.end()].trim().to_string(),
            None => line.to_string(),
        }
    }

    pub fn feature(n: &Value) -> Option<String> {
        let kind = string(&n["type"])?;
        let v = &n["value"];
        let value: Option<String> = match v {
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(x) => Some(x.to_string()),
            _ => string(v),
        };
        let vs = value.as_deref();
        Some(match kind.as_str() {
            "NO_OF_PLAYERS" => return value.map(|v| if v == "1" { "1 player".into() } else { format!("{v} players") }),
            "NO_OF_ONLINE_PLAYERS" | "NO_OF_NETWORK_PLAYERS" => return value.map(|v| format!("{v} online players")),
            "OFFLINE_PLAY_MODE" => return (vs == Some("true") || vs.is_none()).then(|| "Playable offline".into()),
            "ONLINE_PLAY_MODE" => match vs {
                Some("REQUIRED") => "Online play required".into(),
                Some("OPTIONAL") => "Online play optional".into(),
                _ => "Online play".into(),
            },
            "IN_GAME_PURCHASES" => return (vs != Some("false")).then(|| "In-game purchases".into()),
            "PS5_VIBRATION" | "VIBRATION_FUNCTION_REQUIRED" => "Vibration".into(),
            "PS5_TRIGGER_EFFECT" | "TRIGGER_EFFECT" => "Adaptive triggers".into(),
            "PS5_PRO_ENHANCED" => "PS5 Pro Enhanced".into(),
            "REMOTE_PLAY_SUPPORTED" => return (vs != Some("false")).then(|| "Remote Play".into()),
            "PS_PLUS_REQUIRED" | "ONLINE_PLAY_PS_PLUS_REQUIRED" => return (vs != Some("false")).then(|| "PS Plus for online play".into()),
            "VR_SUPPORT" | "PSVR2_SUPPORT" | "PS_VR2_SUPPORT" => return (vs != Some("false")).then(|| "PS VR2".into()),
            _ => {
                let label = readable(&kind);
                return match vs {
                    Some("true") => Some(label),
                    Some("false") => None,
                    Some(v) => Some(format!("{label}: {}", readable(v))),
                    None => Some(label),
                };
            }
        })
    }

    pub fn parse_concept(c: &Value) -> GameDetails {
        let mut d = GameDetails { name: string(&c["name"]), publisher: string(&c["publisherName"]), ..Default::default() };
        d.concept_id = c["id"].as_i64().map(|i| i.to_string()).or(string(&c["id"]));
        d.minimum_age = c["minimumAge"].as_i64();
        let product = &c["defaultProduct"];
        d.release_date = if c["releaseDate"].is_object() {
            iso_date(&c["releaseDate"]["date"]).or(iso_date(&c["releaseDate"]["value"]))
        } else {
            iso_date(&c["releaseDate"])
        }
        .or(iso_date(&product["releaseDate"]));
        let star = if c["starRating"].is_object() { &c["starRating"] } else { &product["starRating"] };
        d.stars = star["score"].as_f64().or(star["score"].as_str().and_then(|s| s.parse().ok()));
        d.ratings_count = star["total"].as_i64().or(star["total"].as_str().and_then(|s| s.parse().ok()));
        d.edition = string(&product["edition"]["name"]);
        d.price = product["skus"].as_array().and_then(|a| a.first()).and_then(|s| string(&s["displayPrice"]));
        d.sub_genres = strings(&c["localizedSubGenres"]);
        if d.publisher.is_none() {
            d.publisher = string(&product["leadPublisherName"]);
        }
        let notices = c["accessibilityNotices"].as_array().or(product["accessibilityNotices"].as_array()).cloned().unwrap_or_default();
        d.accessibility = notices
            .iter()
            .filter(|n| n["value"].as_bool() != Some(false) && string(&n["value"]).as_deref() != Some("false"))
            .filter_map(|n| string(&n["type"]).map(|t| readable(&t)))
            .collect();
        d.video_count = c["media"]["videos"].as_array().map(Vec::len).unwrap_or(0);
        let localized = strings(&c["localizedGenres"]);
        d.genres = if localized.is_empty() { strings(&c["genres"]).iter().map(|g| readable(g)).collect() } else { localized };
        if d.genres.is_empty() {
            d.genres = strings(&c["subGenres"]).iter().map(|g| readable(g)).collect();
        }
        // Descriptions ({type: SHORT/LONG/…, value: HTML}), HTML stripped.
        let descs: Vec<(String, String)> = c["descriptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let v = e["desc"].as_str().or(e["value"].as_str()).or(e["text"].as_str())?;
                let t = plain_text(v);
                (!t.is_empty()).then(|| (e["type"].as_str().unwrap_or("").to_uppercase(), t))
            })
            .collect();
        let prose: Vec<&(String, String)> = descs.iter().filter(|d| !d.0.contains("COPYRIGHT") && !d.0.contains("LEGAL")).collect();
        d.description = prose.iter().find(|p| p.0 == "LONG").or(prose.iter().max_by_key(|p| p.1.chars().count())).map(|p| p.1.clone());
        d.short_description = prose.iter().find(|p| p.0 == "SHORT").map(|p| p.1.clone()).or(d.description.as_deref().map(first_sentence));
        // Age rating.
        let r = if c["contentRating"].as_object().is_some_and(|o| !o.is_empty()) { &c["contentRating"] } else { &product["contentRating"] };
        if r.is_object() {
            let authority = string(&r["authority"]);
            let desc = string(&r["description"]).or(string(&r["name"]).map(|n| readable(&n)));
            d.rating = match (&desc, &authority) {
                (Some(ds), Some(a)) if ds.starts_with(a.as_str()) => Some(ds.clone()),
                (Some(ds), None) => Some(ds.clone()),
                _ => Some([authority.clone(), desc.clone()].into_iter().flatten().collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty()),
            };
            d.rating_descriptors = r["descriptors"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(r["interactiveElements"].as_array().into_iter().flatten())
                .filter_map(|x| string(&x["description"]).or(string(&x["name"]).map(|n| readable(&n))))
                .collect();
        }
        d.features = c["compatibilityNotices"].as_array().into_iter().flatten().filter_map(feature).collect();
        let images = c["media"]["images"].as_array().into_iter().flatten().chain(c["localizedMedia"]["images"].as_array().into_iter().flatten());
        for img in images {
            let (Some(kind), Some(url)) = (string(&img["type"]).or(string(&img["role"])), string(&img["url"])) else { continue };
            if kind == "SCREENSHOT" {
                d.screenshots.push(url);
            } else {
                d.images.entry(kind).or_insert(url);
            }
        }
        d
    }
}
