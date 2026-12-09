// SPDX-License-Identifier: GPL-3.0-only
// Ports of ControllerInputTests.swift, PSNLibraryTests.swift and the input
// tests in InterpolationTests.swift / GameDetectionTests.swift.
use std::collections::HashSet;

use pixel_input::catalog::{normalize_name, title_id_from_product_id};
use pixel_input::decoder::{VideoCodec, is_keyframe, nal_units};
use pixel_input::discovery;
use pixel_input::feedback::{HapticRing, TriggerEffect, haptic_envelope};
use pixel_input::keyboard::*;
use pixel_input::psn::{OwnedGame, Platform, account, game_info, library};
use pixel_input::remoteplay::{RemotePlaySettings, Resolution, parse_account_id};
use serde_json::json;

#[test]
fn mapping_state() {
    let m = KeyboardMapping::default();
    let (w, d, space) = (InputKey::key(13, "W"), InputKey::key(2, "D"), InputKey::key(49, "x"));
    let s = m.state(&HashSet::from([w.clone(), d.clone(), space.clone(), InputKey::mouse_left()]));
    assert_eq!(s.buttons, PadTarget::Cross.bit());
    assert!(s.r2 == 255 && s.l2 == 0);
    // up-right diagonal at full deflection, y up negative
    assert!(s.lx == 23170 && s.ly == -23170);
    assert!(s.rx == 0 && s.ry == 0);
    assert_eq!(m.state(&HashSet::from([InputKey::key(0, "A"), d])).lx, 0);
    let mut off = m.clone();
    off.enabled = false;
    assert_eq!(off.state(&HashSet::from([w, space])), MappedPadState::default());
}

#[test]
fn rebind() {
    let mut m = KeyboardMapping::default();
    m.bind(PadTarget::Circle, InputKey::key(49, "Space"));
    assert_eq!(m.bindings.get(&PadTarget::Circle), Some(&InputKey::key(49, "")));
    assert!(!m.bindings.contains_key(&PadTarget::Cross));
}

#[test]
fn mapping_json() {
    let data = serde_json::to_string(&KeyboardMapping::default()).unwrap();
    assert_eq!(serde_json::from_str::<KeyboardMapping>(&data).unwrap(), KeyboardMapping::default());
    let old = r#"{"enabled":false,"bindings":{"cross":{"kind":"key","code":49,"label":"Space"},"jump":{"kind":"mouseLeft","code":0,"label":"x"}}}"#;
    let m: KeyboardMapping = serde_json::from_str(old).unwrap();
    assert!(!m.enabled);
    assert_eq!(m.bindings.len(), 1);
    assert_eq!(m.bindings[&PadTarget::Cross], InputKey::key(49, "Space"));
}

#[test]
fn keyboard_presets() {
    for p in presets() {
        let keys: Vec<_> = p.bindings.values().cloned().collect();
        assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len(), "{} binds a key twice", p.id);
        assert!(p.actions.keys().all(|k| p.bindings.contains_key(k)), "{} describes an unbound control", p.id);
    }
    assert_eq!(preset_for_game(Some("gta6")).map(|p| p.id), Some("gta6"));
    assert!(preset_for_game(Some("msm2")).is_none());
    assert!(preset_for_game(None).is_none());
}

#[test]
fn mouse_look() {
    let mut l = MouseLook::new(1.0);
    let mut s = (0, 0);
    for _ in 0..10 {
        l.add(1000.0 / 120.0, 1000.0 / 120.0);
        s = l.tick(1.0 / 120.0);
    }
    assert!(s.0 > 32000 && s.1 > 32000);
    l.reset();
    l.add(-0.5, 0.0);
    let n = l.tick(1.0 / 120.0);
    assert!(n.0 < -((0.15 * 0.65 * 32767.0) as i16) + 100 && n.1 == 0);
    for _ in 0..20 {
        s = l.tick(1.0 / 120.0);
    }
    assert_eq!(s, (0, 0));
}

#[test]
fn trigger_effects() {
    assert_eq!(TriggerEffect::new(0x05, &[]), TriggerEffect::Off);
    assert_eq!(TriggerEffect::new(0x01, &[0, 255]), TriggerEffect::Feedback { start: 0.0, strength: 1.0 });
    assert_eq!(
        TriggerEffect::new(0x25, &[0b0100_0100, 0, 7]),
        TriggerEffect::Weapon { start: 2.0 / 9.0, end: 6.0 / 9.0, strength: 1.0 }
    );
    let force: u32 = 3 | 7 << 27;
    let fb = TriggerEffect::new(
        0x21,
        &[0x01, 0x02, (force & 0xff) as u8, (force >> 8 & 0xff) as u8, (force >> 16 & 0xff) as u8, (force >> 24) as u8],
    );
    let mut v = vec![0.0f32; 10];
    v[0] = 0.5;
    v[9] = 1.0;
    assert_eq!(fb, TriggerEffect::ZonedFeedback(v));
    match TriggerEffect::new(0x26, &[0xff, 0x03, 0, 0, 0, 0, 0, 0, 51, 0]) {
        TriggerEffect::ZonedVibration(_, f) => assert!((f - 0.2).abs() < 1e-6),
        other => panic!("expected vibration, got {other:?}"),
    }
    assert_eq!(TriggerEffect::new(0x01, &[10, 200]).scaled(0.0), TriggerEffect::Off);
}

#[test]
fn haptics_ring() {
    let e = haptic_envelope(&[16384, 0, -16384, 0]);
    assert!(e.0 == 0.5 && e.1 == 0.0);
    let mut ring = HapticRing::new();
    let mut out = vec![1.0f32; 4 * 16];
    ring.push(&vec![8192i16; 2 * 30], 16); // one 10 ms packet = 480 frames
    ring.pull(&mut out);
    assert!(out.iter().all(|v| *v == 0.0)); // not primed yet (< 15 ms)
    ring.push(&vec![8192i16; 2 * 30], 16);
    ring.pull(&mut out);
    assert!(out[0] == 0.0 && out[1] == 0.0 && out[4 * 15 + 2] == 0.25 && out[4 * 15 + 3] == 0.25);
    for _ in 0..10 {
        ring.push(&[0i16; 60], 16);
    }
    assert_eq!(ring.frames(), 1920); // capped at 40 ms
}

#[test]
fn psn_account_id() {
    assert_eq!(account::account_id_from_user_id(1), "AQAAAAAAAAA=");
    assert_eq!(account::account_id_from_user_id(0x0102030405060708), "CAcGBQQDAgE=");
    assert_eq!(account::code_from_redirect("https://remoteplay.dl.playstation.net/remoteplay/redirect?code=abc123&cid=x").as_deref(), Some("abc123"));
    assert_eq!(account::code_from_redirect("https://example.com/?code=1"), None);
    assert_eq!(parse_account_id("AQAAAAAAAAA="), Some([1, 0, 0, 0, 0, 0, 0, 0]));
    assert_eq!(parse_account_id("258"), Some([2, 1, 0, 0, 0, 0, 0, 0]));
    assert_eq!(parse_account_id("nope"), None);
}

#[test]
fn nal_parsing() {
    // HEVC: VPS(32) SPS(33) PPS(34) IDR_W_RADL(19); then a TRAIL_R(1) P-frame
    let idr = [0, 0, 0, 1, 0x40, 0x01, 0xAA, 0, 0, 0, 1, 0x42, 0x01, 0xBB, 0, 0, 1, 0x44, 0x01, 0xCC, 0, 0, 0, 1, 0x26, 0x01, 0xDD, 0xEE];
    let p = [0, 0, 0, 1, 0x02, 0x01, 0x11, 0x22];
    assert_eq!(nal_units(&idr).len(), 4);
    assert!(is_keyframe(&idr, VideoCodec::Hevc));
    assert!(!is_keyframe(&p, VideoCodec::Hevc));
    let h264 = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xCE, 0, 0, 0, 1, 0x65, 0x88];
    assert!(is_keyframe(&h264, VideoCodec::H264));
}

#[test]
fn discovery_parse() {
    let r = "HTTP/1.1 620 Server Standby\nhost-id:ABC123\nhost-type:PS5\nhost-name:Living Room\nsystem-version:09000000\nrunning-app-name:\n";
    let c = discovery::parse(r, "192.168.1.20", 3.0).unwrap();
    assert_eq!(c.host_id, "ABC123");
    assert!(!c.is_awake && c.name == "Living Room" && c.running_app_name.is_none());
    assert!(discovery::parse("garbage", "x", 0.0).is_none());
}

#[test]
fn remote_play_settings_json() {
    // Missing keys (saved by an older build) keep their defaults.
    let s: RemotePlaySettings = serde_json::from_str(r#"{"resolution":720,"fps":60,"codec":"H.264"}"#).unwrap();
    assert_eq!(s.resolution, Resolution::P720);
    assert_eq!(s.fps, 60);
    assert_eq!(s.codec, VideoCodec::H264);
    assert!(s.capture_controls && s.play_audio);
    let back: RemotePlaySettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

#[test]
fn title_ids_and_names() {
    assert_eq!(title_id_from_product_id("UP9000-PPSA03016_00-MARVELSSPIDERMAN2").as_deref(), Some("PPSA03016"));
    assert_eq!(title_id_from_product_id("EP1004-CUSA00419_00-GTAVDIGITALDOWNL").as_deref(), Some("CUSA00419"));
    assert_eq!(title_id_from_product_id("nothing"), None);
    assert_eq!(normalize_name("Marvel’s Spider-Man 2™"), " marvel s spider man 2 ");
    assert_eq!(normalize_name("Pokémon"), " pokemon ");
}

#[test]
fn entitlements() {
    let list = json!([
        {"activeFlag": true, "titleMeta": {"titleId": "PPSA01547_00", "name": "Grand Theft Auto VI", "imageUrl": "https://x/gta.png"}},
        {"activeFlag": false, "titleMeta": {"titleId": "PPSA00001_00", "name": "Expired Plus game"}},
        {"activeFlag": true, "titleMeta": {"titleId": "CUSA00419_00", "name": "Grand Theft Auto V"}},
        {"activeFlag": true, "titleMeta": {"titleId": "NPWR12345_00", "name": "Not a game"}},
        {"activeFlag": true, "gameMeta": {"name": "No title"}},
    ]);
    let g = library::parse_entitlements(list.as_array().unwrap());
    assert_eq!(g.iter().map(|x| x.title_id.as_str()).collect::<Vec<_>>(), ["PPSA01547", "CUSA00419"]);
    assert!(g[0].platform == Platform::Ps5 && g[1].platform == Platform::Ps4);
    assert!(g.iter().all(|x| x.purchased));
    assert_eq!(g[0].image_url.as_deref(), Some("https://x/gta.png"));
}

#[test]
fn played() {
    let g = library::parse_played(
        json!([
            {"titleId": "PPSA03016_00", "name": "Marvel's Spider-Man 2", "category": "ps5_native_game",
             "playCount": 12, "playDuration": "PT43H18M48S", "lastPlayedDateTime": "2026-11-30T21:04:11.000Z"},
            {"titleId": "CUSA00419_00", "name": "Grand Theft Auto V", "category": "ps4_game", "playDuration": "P1DT2H"},
        ])
        .as_array()
        .unwrap(),
    );
    assert_eq!(g.len(), 2);
    assert!(g[0].platform == Platform::Ps5 && g[0].play_count == Some(12));
    assert_eq!(g[0].play_time, Some((43 * 3600 + 18 * 60 + 48) as f64));
    assert_eq!(g[0].last_played, Some(1796072651.0));
    assert!(g[1].platform == Platform::Ps4 && g[1].play_time == Some(26.0 * 3600.0));
}

fn game(id: &str, name: &str, p: Platform, purchased: bool, last: Option<f64>, time: Option<f64>) -> OwnedGame {
    let mut g = library::parse_played(json!([{"titleId": format!("{id}_00"), "name": name}]).as_array().unwrap()).remove(0);
    g.platform = p;
    g.purchased = purchased;
    g.last_played = last;
    g.play_time = time;
    g
}

#[test]
fn merge() {
    let (now, day) = (2_000_000_000.0, 86400.0);
    use Platform::*;
    let bought = vec![
        game("PPSA01547", "Grand Theft Auto VI", Ps5, true, None, None),
        game("CUSA11111", "Ghost of Tsushima", Ps4, true, None, None),
        game("PPSA22222", "Ghost of Tsushima", Ps5, true, None, None),
        game("PPSA33333", "Astro Bot", Ps5, true, None, None),
        game("CUSA00419", "Grand Theft Auto V (PS4™)", Ps4, true, None, None),
        game("PPSA04264", "Grand Theft Auto V (PS5™)", Ps5, true, None, None),
    ];
    let played = vec![
        game("PPSA01547", "Grand Theft Auto VI", Ps5, false, Some(now), Some(3600.0)),
        game("CUSA11111", "Ghost of Tsushima", Ps4, false, Some(now - 3.0 * day), Some(7200.0)),
        game("PPSA44444", "Disc Game", Ps5, false, Some(now - day), None),
    ];
    let g = library::merge(bought, played);
    assert_eq!(
        g.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        ["Grand Theft Auto VI", "Disc Game", "Ghost of Tsushima", "Astro Bot", "Grand Theft Auto V (PS5™)"]
    );
    let ghost = g.iter().find(|x| x.name == "Ghost of Tsushima").unwrap();
    assert!(ghost.title_id == "PPSA22222" && ghost.play_time == Some(7200.0) && ghost.purchased);
    assert!(!g.iter().find(|x| x.name == "Disc Game").unwrap().purchased);
    assert!(g[0].play_time == Some(3600.0) && g[0].purchased);
}

#[test]
fn concept() {
    let c = json!({
        "id": 10000730, "name": "Grand Theft Auto VI", "publisherName": "Rockstar Games", "minimumAge": 18,
        "descriptions": [{"type": "SHORT", "desc": "Experience the biggest GTA."},
                         {"type": "LONG", "desc": "Vice City, USA.<br/><br/>Jason &amp; Lucia&rsquo;s story."}],
        "releaseDate": {"date": "2026-11-18T23:00:00Z", "type": "DAY_MONTH_YEAR"},
        "genres": ["ACTION"], "localizedGenres": [{"value": "Action", "type": "ACTION"}],
        "localizedSubGenres": [{"value": "TPS", "type": "THIRD_PERSON_SHOOTER"}],
        "contentRating": {"authority": "PEGI", "description": "PEGI 18", "name": "PEGI_18",
                          "descriptors": [{"description": "Drugs", "name": "PEGI_DRUGS"}],
                          "interactiveElements": [{"description": "In-Game Purchases"}]},
        "compatibilityNotices": [{"type": "NO_OF_PLAYERS", "value": 1}, {"type": "REMOTE_PLAY_SUPPORTED", "value": true},
                                 {"type": "OFFLINE_PLAY_MODE", "value": false}],
        "accessibilityNotices": [{"type": "LARGE_TEXT", "value": true}, {"type": "MONO_AUDIO", "value": false}],
        "starRating": {"score": 4.76, "total": 488908},
        "defaultProduct": {"edition": {"name": "Ultimate Edition"}, "skus": [{"displayPrice": "$99.99"}]},
        "media": {"images": [{"type": "GAMEHUB_COVER_ART", "url": "https://x/hub.jpg"}, {"type": "LOGO", "url": "https://x/logo.png"},
                             {"type": "SCREENSHOT", "url": "https://x/s1.jpg"}],
                  "videos": [{"type": "PREVIEW"}]},
    });
    let d = game_info::parse_concept(&c);
    assert_eq!(d.short_description.as_deref(), Some("Experience the biggest GTA."));
    assert_eq!(d.description.as_deref(), Some("Vice City, USA.\n\nJason & Lucia’s story."));
    assert!(d.release_date.is_some());
    assert_eq!(d.genres, ["Action"]);
    assert_eq!(d.sub_genres, ["TPS"]);
    assert_eq!(d.rating.as_deref(), Some("PEGI 18"));
    assert_eq!(d.rating_descriptors, ["Drugs", "In-Game Purchases"]);
    assert_eq!(d.features, ["1 player", "Remote Play"]);
    assert_eq!(d.accessibility, ["Large Text"]);
    assert!(d.stars == Some(4.76) && d.ratings_count == Some(488908));
    assert!(d.edition.as_deref() == Some("Ultimate Edition") && d.price.as_deref() == Some("$99.99"));
    assert_eq!(d.hero_url().as_deref(), Some("https://x/hub.jpg"));
    assert!(d.logo_url().is_some() && d.screenshots.len() == 1 && d.video_count == 1);
}

#[test]
fn trophies() {
    let t = game_info::parse_trophies(&json!({"titles": [{"npTitleId": "PPSA01547_00", "trophyTitles": [{
        "progress": 30, "earnedTrophies": {"bronze": 15, "silver": 0, "gold": 1, "platinum": 0},
        "definedTrophies": {"bronze": 46, "silver": 6, "gold": 2, "platinum": 1}, "lastUpdatedDateTime": "2026-11-30T22:44:03Z",
        "rarestTrophies": [{"trophyName": "Heist", "trophyType": "bronze", "trophyEarnedRate": "2.6", "earned": true}]}]}]}))
    .unwrap();
    assert!(t.progress == 30 && t.earned_total() == 16 && t.defined_total() == 55);
    assert!(t.rarest[0].earned_rate == Some(2.6) && t.rarest[0].earned);
    assert!(game_info::parse_trophies(&json!({"titles": [{"npTitleId": "X", "trophyTitles": []}]})).is_none());
}

#[test]
fn chiaki_backend_linked() {
    // ThirdParty/chiaki is built in this checkout: the real backend must link.
    assert!(pixel_input::remoteplay::backend_available(), "{}", pixel_input::remoteplay::backend_version());
}
