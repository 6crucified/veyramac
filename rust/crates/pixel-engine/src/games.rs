// SPDX-License-Identifier: GPL-3.0-only
//! Supported ("Enhanced") games: titles Pixel has a tuned profile for, and
//! the logic that decides which game is on screen.
//!
//! Motion stays at Balanced: with MetalFX it only guides the interpolator,
//! and Quality motion overloaded an M3 Air during GTA VI free-roam.
//! A profile is applied on top of the user's settings while the game is
//! detected and dropped when it is not.

use pixel_core::{FrameGenerationMode, LatencyMode};
use pixel_gpu::QualityMode;
use pixel_input::catalog::{CATALOG, GameEntry, normalize_file_name, normalize_name};
use pixel_input::psn::PresenceGame;

use crate::settings::{EngineSettings, FrameGenerator};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Tuning {
    pub generator: FrameGenerator,
    pub quality: QualityMode,
    pub latency: LatencyMode,
    pub frame_generation: FrameGenerationMode,
    pub remove_repeats: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GameProfile {
    pub key: &'static str,
    pub full_name: &'static str,
    /// Other ways people (and file names) write it.
    pub aliases: &'static [&'static str],
    /// PS5 title IDs (US Store; other regions use other IDs, names cover those).
    pub title_ids: &'static [&'static str],
    /// One line on what the profile changes, for the UI.
    pub summary: &'static str,
    pub tuning: Tuning,
}

impl GameProfile {
    /// Normalized names this profile answers to.
    pub fn keys(&self) -> Vec<String> {
        std::iter::once(self.full_name).chain(self.aliases.iter().copied()).map(normalize_name).collect()
    }
}

const fn tuning(generator: FrameGenerator, fg: FrameGenerationMode) -> Tuning {
    Tuning { generator, quality: QualityMode::Balanced, latency: LatencyMode::Balanced, frame_generation: fg, remove_repeats: true }
}

pub static ALL: [GameProfile; 3] = [
    GameProfile {
        key: "gta6",
        full_name: "Grand Theft Auto VI",
        aliases: &["GTA VI", "GTA 6", "GTA6", "GTAVI", "Grand Theft Auto 6"],
        title_ids: &["PPSA01547"],
        summary: "30 fps open world with fast driving and a busy HUD: MetalFX midpoints guided by Balanced motion, always on.",
        tuning: tuning(FrameGenerator::MetalFx, FrameGenerationMode::On),
    },
    GameProfile {
        key: "007fl",
        full_name: "007 First Light",
        aliases: &["007: First Light", "007 FirstLight", "Bond First Light"],
        title_ids: &["PPSA11386"],
        summary: "Cinematic third-person action: MetalFX midpoints guided by Balanced motion.",
        tuning: tuning(FrameGenerator::MetalFx, FrameGenerationMode::Auto),
    },
    GameProfile {
        key: "msm2",
        full_name: "Marvel's Spider-Man 2",
        aliases: &["Marvel’s Spider-Man 2", "Spider-Man 2", "Spiderman 2", "SpiderMan2", "Spider Man 2"],
        title_ids: &["PPSA03016"],
        summary: "Very fast web-swinging: MetalFX with Balanced motion; pass-through when the game runs its 60 fps mode.",
        tuning: tuning(FrameGenerator::MetalFx, FrameGenerationMode::Auto),
    },
];

/// Store entries (US Store art) for the Enhanced games, so their real logos
/// show without loading the catalog. Pinned into the catalog at launch.
pub fn store_entries() -> Vec<GameEntry> {
    let u = |s: &str| Some(format!("https://image.api.playstation.com/vulcan/ap/rnd/{s}"));
    let e = |id: &str, name: &str, t: &str, logo: &str, cover: &str, banner: &str, kind: &str| GameEntry {
        id: id.into(),
        name: name.into(),
        title_id: Some(t.into()),
        logo_url: u(logo),
        cover_url: u(cover),
        banner_url: u(banner),
        kind: Some(kind.into()),
    };
    vec![
        e(
            "EP1004-PPSA01547_00-GTAVISTANDARD001",
            "Grand Theft Auto VI",
            "PPSA01547",
            "202606/2315/939d117f7c92cfdd07f93a1474b0eb0c196b32514007a4d6.png",
            "202606/1818/2ebe6fa868c682fcd3d7c5bc866bc95697c02aa4c8f16dc2.jpg",
            "202606/1818/e63f579c61876bb569825f90a925245a9a76fb398663926e.jpg",
            "Game Bundle",
        ),
        e(
            "EP3969-PPSA11386_00-007FIRSTLIGHT000",
            "007 First Light",
            "PPSA11386",
            "202507/0215/05536b7400a29dce7d1ff70658ecd47d82782493dbfc1134.png",
            "202507/0215/f54f11bcf773a3bcace540344dc12154973f53d3490b93fc.png",
            "202507/0215/6f46c5453eed7810945ab46d64a15cb634cca0e867c4c0ff.png",
            "Full Game",
        ),
        e(
            "UP9000-PPSA03016_00-MARVELSPIDERMAN2",
            "Marvel’s Spider-Man 2",
            "PPSA03016",
            "202306/1219/7efc65605ba3d2fbeb1334beb6ec902121f3e9a6aa509e38.png",
            "202306/1219/60eca3ac155247e21850c7d075d01ebf0f3f5dbf19ccd2a1.jpg",
            "202306/1219/2028edeaf4c0b60142550a3d6e024b6009853ceb9f51591e.jpg",
            "Full Game",
        ),
    ]
}

pub fn profile_by_title(title_id: Option<&str>, name: Option<&str>) -> Option<&'static GameProfile> {
    if let Some(t) = title_id.map(str::to_uppercase) {
        if let Some(p) = ALL.iter().find(|p| p.title_ids.contains(&t.as_str())) {
            return Some(p);
        }
        // Store entries resolved from the title ID carry the canonical name.
        if let Some(p) = CATALOG.entry_title(&t).and_then(|e| profile_by_name(&e.name)) {
            return Some(p);
        }
    }
    name.and_then(profile_by_name)
}

pub fn profile_by_name(name: &str) -> Option<&'static GameProfile> {
    let n = normalize_name(name);
    ALL.iter().find(|p| p.keys().contains(&n)).or_else(|| {
        // "Grand Theft Auto VI PS5"
        ALL.iter().find(|p| p.keys().iter().any(|k| n.starts_with(k.as_str()) && n.len() - k.len() <= 24))
    })
}

/// Longest alias found as whole words in a file name.
pub fn profile_by_file(file_name: &str) -> Option<&'static GameProfile> {
    let f = normalize_file_name(file_name);
    let mut best: Option<(&'static GameProfile, usize)> = None;
    for p in ALL.iter() {
        for k in p.keys() {
            if f.contains(&k) && k.len() > best.map_or(0, |b| b.1) {
                best = Some((p, k.len()));
            }
        }
    }
    best.map(|b| b.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectionSource {
    Console,
    Psn,
    FileName,
    Manual,
}

impl DetectionSource {
    pub fn label(self) -> &'static str {
        match self {
            DetectionSource::Console => "Reported by the console",
            DetectionSource::Psn => "From your PSN status",
            DetectionSource::FileName => "From the file name",
            DetectionSource::Manual => "Chosen by you",
        }
    }
}

/// The game on screen and how Pixel knows.
#[derive(Clone, Debug)]
pub struct DetectedGame {
    pub name: String,
    pub entry: Option<GameEntry>,
    pub profile: Option<&'static GameProfile>,
    pub source: DetectionSource,
}

impl PartialEq for DetectedGame {
    fn eq(&self, o: &Self) -> bool {
        self.name == o.name && self.entry.as_ref().map(|e| &e.id) == o.entry.as_ref().map(|e| &e.id) && self.source == o.source
    }
}

impl DetectedGame {
    pub fn is_enhanced(&self) -> bool {
        self.profile.is_some()
    }

    /// From the account's PSN presence.
    pub fn from_presence(p: &PresenceGame) -> Option<Self> {
        let mut g = Self::from_console(Some(&p.title_id), Some(&p.name))?;
        g.source = DetectionSource::Psn;
        if g.entry.is_none() {
            g.entry = Some(GameEntry {
                id: p.title_id.clone(),
                name: p.name.clone(),
                title_id: Some(p.title_id.clone()),
                logo_url: None,
                cover_url: p.icon_url.clone(),
                banner_url: None,
                kind: None,
            });
        }
        Some(g)
    }

    /// From the console's running-app fields (Remote Play).
    pub fn from_console(title_id: Option<&str>, name: Option<&str>) -> Option<Self> {
        if title_id.is_none() && name.is_none() {
            return None;
        }
        let entry = title_id.and_then(|t| CATALOG.entry_title(t)).or_else(|| name.and_then(|n| CATALOG.entry_name(n)));
        let profile = profile_by_title(title_id, entry.as_ref().map(|e| e.name.as_str()).or(name));
        let shown = profile
            .map(|p| p.full_name.to_string())
            .or(entry.as_ref().map(|e| e.name.clone()))
            .or(name.map(String::from))
            .or(title_id.map(String::from))?;
        let entry = entry.or_else(|| profile.and_then(|p| CATALOG.entry_name(p.full_name)));
        Some(Self { name: shown, entry, profile, source: DetectionSource::Console })
    }

    /// From a video file's name.
    pub fn from_file(path: &str) -> Option<Self> {
        let file = path.rsplit('/').next().unwrap_or(path);
        if let Some(p) = profile_by_file(file) {
            return Some(Self {
                name: p.full_name.into(),
                entry: CATALOG.entry_name(p.full_name),
                profile: Some(p),
                source: DetectionSource::FileName,
            });
        }
        let e = CATALOG.entry_file(file)?;
        Some(Self { name: e.name.clone(), profile: profile_by_name(&e.name), entry: Some(e), source: DetectionSource::FileName })
    }

    pub fn manual_entry(e: GameEntry) -> Self {
        Self {
            name: e.name.clone(),
            profile: profile_by_title(e.title_id.as_deref(), Some(&e.name)),
            entry: Some(e),
            source: DetectionSource::Manual,
        }
    }

    pub fn manual_profile(p: &'static GameProfile) -> Self {
        Self { name: p.full_name.into(), entry: CATALOG.entry_name(p.full_name), profile: Some(p), source: DetectionSource::Manual }
    }
}

impl EngineSettings {
    /// The user's settings with a game's tuned profile on top.
    pub fn enhanced(&self, profile: Option<&GameProfile>) -> EngineSettings {
        let Some(t) = profile.map(|p| p.tuning) else { return self.clone() };
        let mut s = self.clone();
        s.generator = if t.generator == FrameGenerator::MetalFx && !crate::perf::metalfx_available() {
            FrameGenerator::OpticalFlow
        } else {
            t.generator
        };
        s.quality = t.quality;
        s.latency_mode = t.latency;
        if s.frame_generation != FrameGenerationMode::Off {
            s.frame_generation = t.frame_generation; // the user's "off" wins
        }
        s.remove_repeats = t.remove_repeats;
        s
    }
}
