// SPDX-License-Identifier: GPL-3.0-only
//! PS5 game catalog and "which game is this" matching.
//!
//! Catalog: the PlayStation Store's public web API (the GraphQL endpoint
//! store.playstation.com itself uses; no sign-in), category "PS5 games", all
//! product classes. Each product carries its PS5 title ID inside its product
//! ID (UP9000-PPSA03016_00-…) and the Store's artwork, including the game's
//! official transparent LOGO. The list loads in chunks of 60 as the grid
//! scrolls. Enhanced games are pinned with their Store art.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::psn::http;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameEntry {
    /// Store product ID.
    pub id: String,
    pub name: String,
    #[serde(rename = "titleID")]
    pub title_id: Option<String>,
    #[serde(rename = "logoURL")]
    pub logo_url: Option<String>,
    /// Portrait art for the catalog grid.
    #[serde(rename = "coverURL")]
    pub cover_url: Option<String>,
    /// 4:3 art.
    #[serde(rename = "bannerURL")]
    pub banner_url: Option<String>,
    /// "Full Game", "Game Bundle", "Premium Edition", …
    pub kind: Option<String>,
}

/// Lower-case, accents folded, symbols to spaces, single spaces, padded with
/// spaces so `contains(" x ")` matches whole words only.
pub fn normalize_name(s: &str) -> String {
    let folded: String = s.nfd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).collect::<String>().to_lowercase();
    let mut out = String::new();
    let mut space = true;
    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            space = false;
        } else if !space {
            out.push(' ');
            space = true;
        }
    }
    format!(" {} ", out.trim())
}

/// PS title ID inside a Store product ID ("UP9000-PPSA03016_00-…" -> "PPSA03016").
pub fn title_id_from_product_id(id: &str) -> Option<String> {
    regex::Regex::new(r"(PPSA|CUSA)\d{5}").unwrap().find(id).map(|m| m.as_str().to_string())
}

/// File name -> words ("GTA_VI_gameplay-1080p.mp4" -> " gta vi gameplay 1080p ").
pub fn normalize_file_name(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
    normalize_name(stem)
}

#[derive(Default)]
struct State {
    games: Vec<GameEntry>,
    /// normalized name -> position in games
    index: HashMap<String, usize>,
    by_title: HashMap<String, GameEntry>,
    pinned: Vec<GameEntry>,
    next_offset: usize,
    total: Option<usize>,
    loading: bool,
}

pub struct GameCatalog {
    state: Mutex<State>,
}

pub static CATALOG: LazyLock<GameCatalog> = LazyLock::new(|| GameCatalog { state: Mutex::new(State::default()) });

const ENDPOINT: &str = "https://web.np.playstation.com/api/graphql/v1/op";
/// Store category "PS5 games" and the persisted query store.playstation.com uses to list it.
const PS5_CATEGORY: &str = "d71e8e6d-0940-4e03-bd02-404fc7d31a31";
const GRID_QUERY_HASH: &str = "4ce7d410a4db2c8b635a48c1dcec375906ff63b19dadd87e073f8fd0c0481d35";
pub const PAGE_SIZE: usize = 60;

fn rank(g: &GameEntry) -> u8 {
    match g.kind.as_deref() {
        Some("Full Game") => 0,
        Some("Premium Edition") => 1,
        _ => 2,
    }
}

impl GameCatalog {
    /// Games loaded so far, newest release first.
    pub fn games(&self) -> Vec<GameEntry> {
        self.state.lock().unwrap().games.clone()
    }
    pub fn total(&self) -> Option<usize> {
        self.state.lock().unwrap().total
    }
    pub fn reached_end(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.total.is_some_and(|t| s.next_offset >= t)
    }

    /// Entries that must resolve without loading the catalog (logos for Enhanced games).
    pub fn pin(&self, entries: Vec<GameEntry>) {
        let mut s = self.state.lock().unwrap();
        for e in &entries {
            if let Some(t) = &e.title_id {
                s.by_title.insert(t.clone(), e.clone());
            }
        }
        s.pinned = entries;
    }

    /// Loads the next chunk. Returns how many new games it added (0 at the end
    /// or when a load is already running).
    pub fn load_next_page(&self) -> Result<usize, String> {
        let offset = {
            let mut s = self.state.lock().unwrap();
            if s.loading || s.total.is_some_and(|t| s.next_offset >= t) {
                return Ok(0);
            }
            s.loading = true;
            s.next_offset
        };
        let r = fetch_page(offset, PAGE_SIZE);
        let mut s = self.state.lock().unwrap();
        s.loading = false;
        let (page, count) = r?;
        s.total = Some(count);
        s.next_offset = if page.is_empty() { count } else { offset + PAGE_SIZE };
        Ok(page.into_iter().filter(|g| merge(&mut s, g.clone())).count())
    }

    pub fn entry_title(&self, title_id: &str) -> Option<GameEntry> {
        self.state.lock().unwrap().by_title.get(&title_id.to_uppercase()).cloned()
    }

    pub fn entry_name(&self, name: &str) -> Option<GameEntry> {
        let k = normalize_name(name);
        let s = self.state.lock().unwrap();
        if let Some(p) = s.pinned.iter().find(|p| normalize_name(&p.name) == k) {
            return Some(p.clone());
        }
        if let Some(i) = s.index.get(&k) {
            return Some(s.games[*i].clone());
        }
        // Store names sometimes carry a suffix the console omits (" PS4 & PS5").
        s.games
            .iter()
            .find(|g| {
                let n = normalize_name(&g.name);
                n.starts_with(&k) && n.len() - k.len() <= 24
            })
            .cloned()
    }

    /// Longest loaded game name contained (as whole words) in a file name.
    pub fn entry_file(&self, file_name: &str) -> Option<GameEntry> {
        let f = normalize_file_name(file_name);
        let s = self.state.lock().unwrap();
        s.index.iter().filter(|(k, _)| k.len() >= 10 && f.contains(k.as_str())).max_by_key(|(k, _)| k.len()).map(|(_, i)| s.games[*i].clone())
    }
}

/// One entry per game name; the plain full game wins over bundles of the same name.
fn merge(s: &mut State, g: GameEntry) -> bool {
    if let Some(t) = g.title_id.clone() {
        let replace = match s.by_title.get(&t) {
            None => true,
            Some(old) => rank(&g) < rank(old) && !s.pinned.iter().any(|p| p.title_id.as_deref() == Some(&t)),
        };
        if replace {
            s.by_title.insert(t, g.clone());
        }
    }
    let k = normalize_name(&g.name);
    if let Some(&i) = s.index.get(&k) {
        if rank(&g) < rank(&s.games[i]) {
            s.games[i] = g;
        }
        return false;
    }
    s.index.insert(k, s.games.len());
    s.games.push(g);
    true
}

fn fetch_page(offset: usize, size: usize) -> Result<(Vec<GameEntry>, usize), String> {
    let body = json!({
        "operationName": "categoryGridRetrieve",
        "variables": {
            "id": PS5_CATEGORY,
            "pageArgs": {"size": size, "offset": offset},
            "sortBy": {"name": "productReleaseDate", "isAscending": false},
            // No class filter: some publishers (Rockstar…) sell only bundles / editions.
            "filterBy": [],
            "facetOptions": [],
        },
        "extensions": {"persistedQuery": {"version": 1, "sha256Hash": GRID_QUERY_HASH}},
    });
    let r = http(
        "POST",
        ENDPOINT,
        &[("x-psn-store-locale-override", "en-US")],
        Some(("application/json", body.to_string().into_bytes())),
        true,
        30,
    )?;
    if r.status != 200 {
        return Err(format!("PlayStation Store answered HTTP {}", r.status));
    }
    let root = r.json().ok_or("Unexpected PlayStation Store response")?;
    let grid = &root["data"]["categoryGridRetrieve"];
    if grid.is_null() {
        return Err("Unexpected PlayStation Store response".into());
    }
    let entries: Vec<GameEntry> = grid["products"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let (id, name) = (p["id"].as_str()?, p["name"].as_str()?);
            let mut media: HashMap<String, String> = HashMap::new();
            for m in p["media"].as_array().into_iter().flatten() {
                if let (Some(role), Some("IMAGE"), Some(u)) = (m["role"].as_str(), m["type"].as_str(), m["url"].as_str()) {
                    media.entry(role.into()).or_insert(u.into());
                }
            }
            let pick = |keys: &[&str]| keys.iter().find_map(|k| media.get(*k).cloned());
            Some(GameEntry {
                id: id.into(),
                name: name.trim().into(),
                title_id: title_id_from_product_id(id),
                logo_url: pick(&["LOGO"]),
                cover_url: pick(&["PORTRAIT_BANNER", "GAMEHUB_COVER_ART", "EDITION_KEY_ART"]),
                banner_url: pick(&["FOUR_BY_THREE_BANNER", "EDITION_KEY_ART"]),
                kind: p["localizedStoreDisplayClassification"].as_str().map(String::from),
            })
        })
        .collect();
    let total = grid["pageInfo"]["totalCount"].as_u64().map(|t| t as usize).unwrap_or(offset + entries.len());
    Ok((entries, total))
}

#[allow(dead_code)]
fn _value(_: Value) {}
