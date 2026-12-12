// SPDX-License-Identifier: GPL-3.0-only
//! App state and actions (the SwiftUI app's `AppModel`). Blocking work
//! (provider start/stop, discovery, PSN) runs on gpui's background executor;
//! results come back on the main thread.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::Arc;
use std::time::Duration;

use gpui::*;
use pixel_core::{FrameGenerationMode, InputEndpoint, SourceKind};
use pixel_engine::games::{self, DetectedGame, GameProfile};
use pixel_engine::perf::{Options, PerformanceTest, Progress, Report};
use pixel_engine::settings::{EngineMetrics, EngineSettings, UpscalingMode};
use pixel_engine::Engine;
use pixel_input::catalog::{CATALOG, GameEntry, normalize_name};
use pixel_input::discovery::{self, DiscoveredConsole};
use pixel_input::file::TEST_PATTERN_ID;
use pixel_input::keychain::{self, PairedConsole};
use pixel_input::network::{self, Link, NetworkReport};
use pixel_input::psn::{self, CloudConsole, GameDetails, InstalledTitle, OwnedGame, PresenceGame, TrophyProgress};

use crate::input::TextInput;
use crate::keyinput::KeyboardInput;
use crate::native;
use crate::palette::ArtPalette;
use crate::update::{self, UpdateState};
use crate::video::VideoHost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Dashboard,
    Games,
    Settings,
    RemotePlay,
    Keyboard,
    Test,
    Diagnostics,
}

impl Pane {
    pub const ALL: [Pane; 7] = [Pane::Dashboard, Pane::Games, Pane::Settings, Pane::RemotePlay, Pane::Keyboard, Pane::Test, Pane::Diagnostics];
    pub fn title(self) -> &'static str {
        match self {
            Pane::Dashboard => "Play",
            Pane::Games => "Games",
            Pane::Settings => "Settings",
            Pane::RemotePlay => "Remote Play",
            Pane::Keyboard => "Keyboard",
            Pane::Test => "Benchmark",
            Pane::Diagnostics => "Diagnostics",
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Pane::Dashboard => "▶",
            Pane::Games => "▦",
            Pane::Settings => "≡",
            Pane::RemotePlay => "◎",
            Pane::Keyboard => "⌨",
            Pane::Test => "◔",
            Pane::Diagnostics => "∿",
        }
    }
}

pub fn source_short(k: SourceKind) -> &'static str {
    match k {
        SourceKind::File => "File",
        SourceKind::RemotePlay => "Remote Play",
        SourceKind::CaptureCard => "Capture",
    }
}

pub enum PerfPhase {
    Idle,
    Running(Progress),
    Done(Box<Report>),
    Failed(String),
}

/// What a game page loads from PSN, per title for the session.
#[derive(Clone, Default)]
pub struct GamePageData {
    pub details: Option<GameDetails>,
    pub details_failed: bool,
    pub trophies: Option<TrophyProgress>,
    pub trophies_loaded: bool,
    pub palette: Option<ArtPalette>,
    pub palette_url: Option<String>,
}

/// Messages from AppKit callbacks and engine threads.
pub enum Msg {
    LoginPin(bool, Sender<Option<String>>),
    SignIn(SignInKind, Result<String, String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignInKind {
    AccountId,
    Presence,
}

pub struct FpsHistory {
    pub source: VecDeque<f64>,
    pub output: VecDeque<f64>,
}

impl FpsHistory {
    pub const CAPACITY: usize = 120;
    fn add(&mut self, m: &EngineMetrics) {
        self.source.push_back(m.content_fps);
        self.output.push_back(m.output_fps);
        while self.source.len() > Self::CAPACITY {
            self.source.pop_front();
        }
        while self.output.len() > Self::CAPACITY {
            self.output.pop_front();
        }
    }
}

/// Text fields owned by panes (entities so focus survives re-renders).
pub struct Forms {
    pub rp_host: Entity<TextInput>,
    pub rp_account: Entity<TextInput>,
    pub rp_pin: Entity<TextInput>,
    pub games_search: Entity<TextInput>,
    pub picker_search: Entity<TextInput>,
    pub login_pin: Entity<TextInput>,
    pub npsso: Entity<TextInput>,
    pub ob_host: Entity<TextInput>,
    pub ob_account: Entity<TextInput>,
    pub ob_pin: Entity<TextInput>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ObPath {
    None,
    RemotePlay,
    Capture,
}

pub struct Onboarding {
    pub path: ObPath,
    /// 0 find, 1 sign in, 2 PIN, 3 network
    pub step: usize,
    pub console_name: String,
    pub busy: bool,
    pub message: Option<String>,
    pub paired: Option<PairedConsole>,
    pub know_id: bool,
}

pub struct AppModel {
    pub engine: Option<Arc<Engine>>,
    pub startup_error: Option<String>,
    pub settings: EngineSettings,
    pub metrics: EngineMetrics,
    pub fps: FpsHistory,
    pub keyboard: Rc<RefCell<KeyboardInput>>,
    pub now_playing: Option<DetectedGame>,
    pub manual_game: Option<DetectedGame>,
    pub catalog: Vec<GameEntry>,
    pub catalog_status: String,
    pub catalog_loading: bool,
    pub show_game_picker: bool,
    pub psn_linked: bool,
    pub show_psn_link: bool,
    presence_game: Option<PresenceGame>,
    pub cloud_consoles: Vec<CloudConsole>,
    pub launching_game: Option<String>,
    pub cloud_error: Option<String>,
    pub library: Vec<OwnedGame>,
    pub library_loaded: bool,
    pub library_error: Option<String>,
    library_loading: bool,
    pub open_game: Option<OwnedGame>,
    pub game_pages: HashMap<String, GamePageData>,
    pub filter_enhanced: bool,
    pub filter_installed: bool,
    pub source_kind: SourceKind,
    pub endpoints: Vec<InputEndpoint>,
    pub selected_endpoint_id: Option<String>,
    pub is_running: bool,
    pub is_busy: bool,
    pub alert: Option<String>,
    pub consoles: Vec<DiscoveredConsole>,
    pub paired: Vec<PairedConsole>,
    pub pairing_status: Option<String>,
    pub login_pin_request: Option<(bool, Sender<Option<String>>)>,
    pub selected_screen: usize,
    pub pane: Pane,
    pub show_onboarding: bool,
    pub onboarding: Onboarding,
    pub network: Option<NetworkReport>,
    pub awdl_paused: bool,
    pub frame_gen_enabled: bool,
    pub upscaling_enabled: bool,
    pub show_source_preview: bool,
    /// Full-screen player: the window shows only the video (no sidebar,
    /// stats, graph or on-screen controls). Not macOS full screen.
    pub theater: bool,
    /// Settings: the Advanced section is open.
    pub show_advanced: bool,
    /// Space available to the player last frame (the picture is fitted into it).
    pub player_area: std::rc::Rc<std::cell::Cell<gpui::Size<gpui::Pixels>>>,
    pub auto_optimize_wifi: bool,
    pub perf: PerfPhase,
    perf_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub autopilot_running: bool,
    pub more_text: bool,
    opened_files: Vec<InputEndpoint>,
    file_detection: Option<(String, Option<DetectedGame>)>,
    pub video: VideoHost,
    pub forms: Forms,
    pub msgs_tx: Sender<Msg>,
    msgs_rx: Receiver<Msg>,
    pub sign_in_status: Option<String>,
    pub sign_in_working: bool,
    pub update: UpdateState,
    /// When GitHub was last asked for a new release.
    pub last_update_check: Option<std::time::Instant>,
}

/// PIXEL_NO_KEYCHAIN=1 skips Keychain reads at launch (test runs of fresh builds,
/// which macOS would otherwise stop with an access prompt).
fn no_keychain() -> bool {
    std::env::var_os("PIXEL_NO_KEYCHAIN").is_some()
}

fn stored_switch(key: &str) -> bool {
    native::get_bool(key).or_else(|| native::get_bool("enhancementsEnabled")).unwrap_or(true)
}

impl AppModel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let saved = native::get_data("settings").and_then(|d| serde_json::from_slice::<EngineSettings>(&d).ok());
        let settings = saved.filter(|s| s.version == EngineSettings::default().version).unwrap_or_default();
        let (engine, startup_error) = match Engine::new() {
            Ok(e) => (Some(e), None),
            Err(e) => (None, Some(e.0)),
        };
        let (tx, rx) = channel();
        if let Some(e) = &engine {
            e.update_settings(settings.clone());
            let t2 = tx.clone();
            e.remote_play.set_login_pin_handler(Some(Arc::new(move |incorrect| {
                let (rtx, rrx) = channel();
                let _ = t2.send(Msg::LoginPin(incorrect, rtx));
                rrx.recv().ok().flatten()
            })));
        }
        let keyboard = Rc::new(RefCell::new(KeyboardInput::new(engine.clone())));
        CATALOG.pin(games::store_entries());
        let mk = |cx: &mut Context<Self>, p: &str| cx.new(|cx| TextInput::new(cx, p));
        let forms = Forms {
            rp_host: mk(cx, "Console IP address"),
            rp_account: mk(cx, "PSN account ID"),
            rp_pin: cx.new(|cx| TextInput::new(cx, "8-digit PIN  (PS5 › Settings › System › Remote Play › Link Device)").digits(8).secure()),
            games_search: mk(cx, "Search your games"),
            picker_search: mk(cx, "Search PS5 games"),
            login_pin: cx.new(|cx| TextInput::new(cx, "Passcode").secure()),
            npsso: cx.new(|cx| TextInput::new(cx, "npsso (64 characters)").secure()),
            ob_host: mk(cx, "Or type the PS5's IP address"),
            ob_account: mk(cx, "Account ID (base64 or number)"),
            ob_pin: cx.new(|cx| TextInput::new(cx, "12345678").digits(8).font_size(30.)),
        };
        let mut m = Self {
            engine,
            startup_error,
            settings,
            metrics: EngineMetrics { status: "Idle".into(), thermal: "nominal".into(), ..Default::default() },
            fps: FpsHistory { source: VecDeque::new(), output: VecDeque::new() },
            keyboard,
            now_playing: None,
            manual_game: None,
            catalog: vec![],
            catalog_status: String::new(),
            catalog_loading: false,
            show_game_picker: false,
            // Read from the Keychain after the window is up (see below).
            psn_linked: false,
            show_psn_link: false,
            presence_game: None,
            cloud_consoles: vec![],
            launching_game: None,
            cloud_error: None,
            library: vec![],
            library_loaded: false,
            library_error: None,
            library_loading: false,
            open_game: None,
            game_pages: HashMap::new(),
            filter_enhanced: false,
            filter_installed: false,
            source_kind: SourceKind::CaptureCard,
            endpoints: vec![],
            selected_endpoint_id: None,
            is_running: false,
            is_busy: false,
            alert: None,
            consoles: vec![],
            paired: vec![],
            pairing_status: None,
            login_pin_request: None,
            selected_screen: 0,
            pane: Pane::Dashboard,
            show_onboarding: !native::get_bool("onboarded").unwrap_or(false),
            onboarding: Onboarding { path: ObPath::None, step: 0, console_name: String::new(), busy: false, message: None, paired: None, know_id: false },
            network: None,
            awdl_paused: false,
            frame_gen_enabled: stored_switch("frameGenEnabled"),
            upscaling_enabled: stored_switch("upscalingEnabled"),
            show_source_preview: native::get_bool("showSourcePreview").unwrap_or(true),
            theater: false,
            show_advanced: false,
            player_area: Default::default(),
            auto_optimize_wifi: native::get_bool("autoOptimizeWiFi").unwrap_or(false),
            perf: PerfPhase::Idle,
            perf_cancel: None,
            autopilot_running: false,
            more_text: false,
            opened_files: vec![],
            file_detection: None,
            video: VideoHost::default(),
            forms,
            msgs_tx: tx,
            msgs_rx: rx,
            sign_in_status: None,
            sign_in_working: false,
            update: UpdateState::default(),
            last_update_check: None,
        };
        // PIXEL_PANE=<title> opens that pane (test runs).
        if let Ok(p) = std::env::var("PIXEL_PANE") {
            if let Some(p) = Pane::ALL.iter().find(|x| x.title().eq_ignore_ascii_case(&p)) {
                m.pane = *p;
            }
        }
        m.push_settings();
        m.start_loops(cx);
        m.refresh_endpoints(cx);
        // PIXEL_AUTOSTART=remoteplay starts the first paired console on launch;
        // PIXEL_AUTOSTART=pattern starts the synthetic test pattern.
        if std::env::var("PIXEL_AUTOSTART").as_deref() == Ok("pattern") {
            m.start_test_pattern(cx);
        }
        // Keychain reads can stop for an access prompt (every new build has a
        // new signature, updates included). Done on the main thread before the
        // window existed, that left the app running with no window until the
        // prompt was answered; do them in the background instead.
        if !no_keychain() {
            m.bg(
                cx,
                || (psn::is_linked(), keychain::all_consoles()),
                |m, (linked, paired), cx| {
                    m.psn_linked = linked;
                    m.paired = paired;
                    m.detect_game();
                    if std::env::var("PIXEL_AUTOSTART").as_deref() == Ok("remoteplay") {
                        if let Some(c) = m.paired.first().cloned() {
                            m.start_remote_play(c, cx);
                        }
                    }
                },
            );
        }
        m
    }

    // ---- loops

    fn start_loops(&self, cx: &mut Context<Self>) {
        // Updates: shortly after launch, then every 30 min (release builds
        // only); also when the window comes forward (see main.rs).
        if !update::is_dev_build() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                loop {
                    if this.update(cx, |m, cx| m.check_for_updates_if_stale(cx)).is_err() {
                        return;
                    }
                    cx.background_executor().timer(Duration::from_secs(30 * 60)).await;
                }
            })
            .detach();
        }
        // Metrics every 250 ms (the engine publishes at that rate), messages,
        // image arrivals, output window sizing.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if this.update(cx, |m, cx| m.tick(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        // PSN presence every 5 s while a console stream or capture runs.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let Ok(poll) = this.update(cx, |m, _| m.psn_linked && m.is_running && m.metrics.source_kind != Some(SourceKind::File)) else {
                    return;
                };
                if poll {
                    let r = cx.background_executor().spawn(async move { psn::current_game() }).await;
                    let _ = this.update(cx, |m, cx| {
                        match r {
                            Ok(p) => {
                                if p != m.presence_game {
                                    m.presence_game = p;
                                    m.detect_game();
                                }
                            }
                            Err(_) if !psn::is_linked() => {
                                m.psn_linked = false;
                                m.presence_game = None;
                                m.detect_game();
                            }
                            Err(_) => {}
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = &self.engine {
            let m = e.metrics();
            if m != self.metrics {
                self.metrics = m;
                if self.is_running {
                    self.fps.add(&self.metrics);
                }
                self.detect_game();
                self.update_keyboard_active();
            }
        }
        while let Ok(msg) = self.msgs_rx.try_recv() {
            match msg {
                Msg::LoginPin(incorrect, reply) => self.login_pin_request = Some((incorrect, reply)),
                Msg::SignIn(kind, r) => self.sign_in_finished(kind, r, cx),
            }
        }
        self.video.sync_output_window();
        cx.notify();
    }

    /// Runs `work` on the background executor, then `done` on the main thread.
    pub fn bg<R: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> R + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let task = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |m, cx| {
                done(m, r, cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ---- settings

    pub fn set_settings(&mut self, f: impl FnOnce(&mut EngineSettings), cx: &mut Context<Self>) {
        let old_fg = self.settings.frame_generation;
        f(&mut self.settings);
        if old_fg == FrameGenerationMode::Off && self.settings.frame_generation != FrameGenerationMode::Off && self.frame_gen_enabled {
            self.warn_if_source_already_fast();
        }
        if let Ok(d) = serde_json::to_vec(&self.settings) {
            native::set_data("settings", &d);
        }
        self.push_settings();
        cx.notify();
    }

    pub fn set_frame_gen_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        let was = self.frame_gen_enabled;
        self.frame_gen_enabled = on;
        native::set_bool("frameGenEnabled", on);
        self.push_settings();
        if on && !was {
            self.warn_if_source_already_fast();
        }
        cx.notify();
    }

    pub fn set_upscaling_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.upscaling_enabled = on;
        native::set_bool("upscalingEnabled", on);
        self.push_settings();
        cx.notify();
    }

    pub fn set_source_preview(&mut self, on: bool, cx: &mut Context<Self>) {
        self.show_source_preview = on;
        native::set_bool("showSourcePreview", on);
        cx.notify();
    }

    pub fn set_auto_optimize_wifi(&mut self, on: bool, cx: &mut Context<Self>) {
        self.auto_optimize_wifi = on;
        native::set_bool("autoOptimizeWiFi", on);
        cx.notify();
    }

    /// The settings the engine actually runs with.
    pub fn effective_settings(&self) -> EngineSettings {
        let mut s = self.settings.enhanced(self.now_playing.as_ref().and_then(|g| g.profile));
        if !self.frame_gen_enabled {
            s.frame_generation = FrameGenerationMode::Off; // sidebar switches win
        }
        if !self.upscaling_enabled {
            s.upscaling = UpscalingMode::Standard;
        }
        s
    }

    fn push_settings(&self) {
        if let Some(e) = &self.engine {
            e.update_settings(self.effective_settings());
        }
    }

    /// Frame generation only adds pictures when the source is slower than the display.
    fn warn_if_source_already_fast(&mut self) {
        if !self.is_running {
            return;
        }
        let (fps, hz) = (self.metrics.content_fps, self.metrics.display_hz);
        if fps <= 0.0 || hz <= 0.0 || fps < hz * 0.9 {
            return;
        }
        let game = self.now_playing.as_ref().map(|g| g.name.clone()).unwrap_or("The source".into());
        self.alert = Some(format!(
            "{game} is already running at {} fps, the full refresh rate of your {} Hz display, so there are no gaps for frame generation to fill. Pixel keeps showing the real frames untouched (no added latency).\n\nFrame generation stays armed: it starts by itself if the game drops to 30 fps (many games do in their quality mode), or on a 120 Hz display. To use it now, pick the game's 30 fps / quality mode.",
            fps.round() as i64,
            hz.round() as i64
        ));
    }

    fn update_keyboard_active(&self) {
        let on = self.is_running && self.metrics.controls_linked;
        self.keyboard.borrow_mut().set_active(on);
    }

    // ---- games

    pub fn detect_game(&mut self) {
        let g = if let Some(m) = &self.manual_game {
            Some(m.clone())
        } else if self.is_running || self.is_busy {
            match self.metrics.source_kind {
                Some(SourceKind::RemotePlay) | Some(SourceKind::CaptureCard) => {
                    // PS4 consoles name the game in discovery; PS5s and capture cards need PSN presence.
                    let s = &self.metrics.source;
                    DetectedGame::from_console(s.running_app_title_id.as_deref(), s.running_app_name.as_deref())
                        .or_else(|| self.presence_game.as_ref().and_then(DetectedGame::from_presence))
                }
                Some(SourceKind::File) => match &self.selected_endpoint_id {
                    Some(id) if id != TEST_PATTERN_ID => {
                        if self.file_detection.as_ref().map(|f| &f.0) != Some(id) {
                            self.file_detection = Some((id.clone(), DetectedGame::from_file(id)));
                        }
                        self.file_detection.as_ref().and_then(|f| f.1.clone())
                    }
                    _ => None,
                },
                None => None,
            }
        } else {
            None
        };
        if g == self.now_playing {
            return;
        }
        let profile_changed = g.as_ref().and_then(|g| g.profile).map(|p| p.key) != self.now_playing.as_ref().and_then(|g| g.profile).map(|p| p.key);
        self.now_playing = g;
        if profile_changed {
            self.push_settings();
        }
    }

    pub fn set_manual_game(&mut self, g: Option<DetectedGame>, cx: &mut Context<Self>) {
        self.manual_game = g;
        self.detect_game();
        cx.notify();
    }

    pub fn refresh_installed(&mut self, cx: &mut Context<Self>) {
        if !self.psn_linked {
            return;
        }
        self.cloud_error = None;
        self.bg(cx, psn::cloud::consoles, |m, r, _| match r {
            Ok(c) => {
                eprintln!("psn: {} console(s), {} installed games", c.len(), c.iter().map(|x| x.installed.len()).sum::<usize>());
                m.cloud_consoles = c;
            }
            Err(e) => {
                eprintln!("psn: console list failed: {e}");
                m.cloud_error = Some(e);
                if !psn::is_linked() {
                    m.psn_linked = false;
                }
            }
        });
    }

    pub fn refresh_library(&mut self, cx: &mut Context<Self>) {
        if !self.psn_linked || self.library_loading {
            return;
        }
        self.library_loading = true;
        self.library_error = None;
        self.bg(cx, psn::library::games, |m, r, _| {
            match r {
                Ok(l) => {
                    eprintln!("psn: library {} games", l.len());
                    m.library = l;
                }
                Err(e) => {
                    eprintln!("psn: library failed: {e}");
                    m.library_error = Some(e);
                    if !psn::is_linked() {
                        m.psn_linked = false;
                    }
                }
            }
            m.library_loaded = true;
            m.library_loading = false;
        });
    }

    /// The owned game an Enhanced profile matches (title ID, then name).
    pub fn owned(&self, p: &GameProfile) -> Option<OwnedGame> {
        self.library
            .iter()
            .find(|g| p.title_ids.contains(&g.title_id.as_str()))
            .or_else(|| self.library.iter().find(|g| games::profile_by_name(&g.name).map(|x| x.key) == Some(p.key)))
            .cloned()
    }

    /// The console and installed copy of a Store game, if any.
    pub fn installed(&self, e: &GameEntry) -> Option<(CloudConsole, InstalledTitle)> {
        let n = normalize_name(&e.name);
        for c in &self.cloud_consoles {
            if let Some(id) = &e.title_id {
                if let Some(t) = c.installed.iter().find(|t| &t.base_id() == id) {
                    return Some((c.clone(), t.clone()));
                }
            }
            if let Some(t) = c.installed.iter().find(|t| normalize_name(&t.name) == n) {
                return Some((c.clone(), t.clone()));
            }
        }
        None
    }

    /// Starts the game on the PS5 through PSN (wakes it), then opens Remote Play.
    pub fn launch_on_ps5(&mut self, e: GameEntry, cx: &mut Context<Self>) {
        let Some((console, title)) = self.installed(&e) else {
            self.alert = Some(format!("{} is not installed on your PS5.", e.name));
            return;
        };
        self.launching_game = Some(e.name.clone());
        let name = e.name.clone();
        self.bg(cx, move || psn::cloud::launch(&title.title_id, &console.duid), move |m, r, cx| {
            match r {
                Ok(()) => {
                    m.pane = Pane::Dashboard;
                    if !m.is_running {
                        if let Some(c) = m.paired.first().cloned() {
                            // The console wakes and loads the game; Remote Play waits for it.
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(Duration::from_secs(4)).await;
                                let _ = this.update(cx, |m, cx| m.start_remote_play(c, cx));
                            })
                            .detach();
                        }
                    }
                }
                Err(err) => {
                    m.alert = Some(format!("Could not start {name}: {err}\n\nOn the PS5, turn on Settings › System › Power Saving › Features Available in Rest Mode › Stay Connected to the Internet."));
                }
            }
            m.launching_game = None;
        });
    }

    pub fn unlink_psn(&mut self, cx: &mut Context<Self>) {
        psn::unlink();
        self.psn_linked = false;
        self.cloud_consoles.clear();
        self.library.clear();
        self.library_loaded = false;
        self.open_game = None;
        self.presence_game = None;
        self.detect_game();
        cx.notify();
    }

    /// Loads the next chunk of the PS5 list (game picker search).
    pub fn load_more_games(&mut self, cx: &mut Context<Self>) {
        if self.catalog_loading || CATALOG.reached_end() {
            return;
        }
        self.catalog_loading = true;
        self.bg(cx, || CATALOG.load_next_page(), |m, r, _| {
            match r {
                Ok(_) => {
                    m.catalog = CATALOG.games();
                    m.catalog_status = CATALOG.total().map(|t| format!("{} of {t} PS5 products · PlayStation Store", m.catalog.len())).unwrap_or_default();
                    m.file_detection = None;
                    m.detect_game();
                }
                Err(e) => m.catalog_status = format!("PlayStation Store unavailable: {e}"),
            }
            m.catalog_loading = false;
        });
    }

    /// Loads a game page's details, trophies and art palette (cached per title).
    pub fn load_game_page(&mut self, g: &OwnedGame, cx: &mut Context<Self>) {
        let id = g.title_id.clone();
        if self.game_pages.contains_key(&id) {
            return;
        }
        self.game_pages.insert(id.clone(), GamePageData::default());
        let i2 = id.clone();
        self.bg(cx, move || psn::game_info::details(&i2), {
            let id = id.clone();
            move |m, r, _| {
                let p = m.game_pages.entry(id).or_default();
                match r {
                    Ok(d) => p.details = Some(d),
                    Err(e) => {
                        eprintln!("psn: details failed: {e}");
                        p.details_failed = true;
                    }
                }
            }
        });
        let i3 = id.clone();
        self.bg(cx, move || psn::game_info::trophies(&i3).ok().flatten(), move |m, r, _| {
            let p = m.game_pages.entry(id).or_default();
            p.trophies = r;
            p.trophies_loaded = true;
        });
    }

    /// Palette for a page, once its art bytes are loaded.
    pub fn page_palette(&mut self, id: &str, art: Option<&str>) -> Option<ArtPalette> {
        let p = self.game_pages.get_mut(id)?;
        if p.palette.is_none() {
            if let Some(url) = art {
                if p.palette_url.as_deref() != Some(url) {
                    if let Some(b) = crate::images::bytes(url) {
                        p.palette = ArtPalette::from_bytes(&b);
                        p.palette_url = Some(url.into());
                    } else {
                        crate::images::get(url);
                    }
                }
            }
        }
        p.palette
    }

    // ---- sources

    pub fn selected_endpoint(&self) -> Option<InputEndpoint> {
        self.endpoints.iter().find(|e| Some(&e.id) == self.selected_endpoint_id.as_ref()).cloned()
    }

    pub fn refresh_endpoints(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        let kind = self.source_kind;
        self.bg(cx, move || engine.provider(kind).endpoints(), move |m, mut list, _| {
            if m.source_kind != kind {
                return;
            }
            // Opened files are not discovered by the provider; keep them listed.
            if kind == SourceKind::File {
                let mut files: Vec<_> = m.opened_files.iter().rev().cloned().collect();
                files.append(&mut list);
                list = files;
            }
            if m.selected_endpoint_id.as_ref().is_none_or(|id| !list.iter().any(|e| &e.id == id)) {
                m.selected_endpoint_id = list.iter().find(|e| !e.id.starts_with("unpaired:")).map(|e| e.id.clone());
            }
            m.endpoints = list;
        });
    }

    pub fn set_source_kind(&mut self, k: SourceKind, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        self.source_kind = k;
        self.refresh_endpoints(cx);
        cx.notify();
    }

    /// Asks GitHub for a newer release. `manual`: also report "up to date" and
    /// errors (automatic checks stay quiet on failure).
    /// Checks again when the app comes forward, at most every 10 minutes.
    pub fn check_for_updates_if_stale(&mut self, cx: &mut Context<Self>) {
        if update::is_dev_build() || self.last_update_check.is_some_and(|t| t.elapsed() < Duration::from_secs(10 * 60)) {
            return;
        }
        self.check_for_updates(false, cx);
    }

    pub fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.last_update_check = Some(std::time::Instant::now());
        if matches!(self.update, UpdateState::Checking | UpdateState::Installing(_)) {
            return;
        }
        if manual {
            self.update = UpdateState::Checking;
        }
        let task = cx.background_executor().spawn(async move { update::check() });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |m, cx| {
                if matches!(m.update, UpdateState::Installing(_)) {
                    return;
                }
                m.update = match r {
                    Ok(Some(rel)) => UpdateState::Available(rel),
                    Ok(None) if manual => UpdateState::UpToDate,
                    Err(e) if manual => UpdateState::Failed(e),
                    _ => std::mem::take(&mut m.update).idle_unless_available(),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Downloads the available release, then quits so the swap script can
    /// replace the bundle and relaunch it.
    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available(rel) = self.update.clone() else { return };
        if self.is_running {
            self.stop(cx);
        }
        self.update = UpdateState::Installing(rel.version.clone());
        let task = cx.background_executor().spawn(async move { update::prepare(&rel) });
        cx.spawn(async move |this, cx| {
            let r = task.await.and_then(|script| update::launch(&script));
            let _ = this.update(cx, |m, cx| match r {
                Ok(()) => cx.quit(),
                Err(e) => {
                    m.update = UpdateState::Failed(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The open panel is modal (nested event loop): run it from a task, not
    /// inside the gpui update that called this (see `views::menu_then`).
    /// `play`: start playing the chosen file.
    pub fn open_file(&mut self, play: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Some(path) = native::open_video_panel() {
                let _ = this.update(cx, |m, cx| {
                    m.select_file(&path);
                    if play {
                        m.start(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Makes `path` the selected input (file picker, drag and drop).
    pub fn select_file(&mut self, path: &str) {
        self.source_kind = SourceKind::File;
        let ep = InputEndpoint {
            id: path.into(),
            name: path.rsplit('/').next().unwrap_or(path).into(),
            detail: "Video file".into(),
            kind: SourceKind::File,
        };
        self.opened_files.retain(|e| e != &ep);
        self.opened_files.push(ep.clone());
        if !self.endpoints.contains(&ep) {
            self.endpoints.insert(0, ep.clone());
        }
        self.selected_endpoint_id = Some(ep.id);
    }

    /// Opens a file and starts playing it straight away.
    pub fn play_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.select_file(path);
        if self.is_running {
            let path = path.to_string();
            self.stop_then(cx, move |m, cx| {
                m.select_file(&path);
                m.start(cx);
            });
        } else {
            self.start(cx);
        }
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        if matches!(self.perf, PerfPhase::Running(_)) {
            self.alert = Some("Wait for the performance test to finish, or cancel it, before starting a stream.".into());
            return;
        }
        let (Some(engine), Some(ep)) = (self.engine.clone(), self.selected_endpoint()) else {
            self.alert = Some("Select an input first.".into());
            return;
        };
        if ep.id.starts_with("unpaired:") {
            // Straight to pairing with the console's address filled in.
            let host = ep.detail.split(' ').next().unwrap_or("").to_string();
            self.forms.rp_host.update(cx, |t, cx| t.set_text(&host, cx));
            self.pairing_status = Some(format!(
                "{} is not paired yet. Sign in with PlayStation, enter the PIN from the PS5 (Settings › System › Remote Play › Link Device), then press Pair.",
                ep.name
            ));
            self.pane = Pane::RemotePlay;
            return;
        }
        self.is_busy = true;
        let (auto_wifi, awdl_paused) = (self.auto_optimize_wifi, self.awdl_paused);
        let host = self.console_host();
        self.bg(
            cx,
            move || {
                // Remote Play on Wi-Fi: apply the optimization the user opted into.
                let mut report = None;
                let mut paused = false;
                if ep.kind == SourceKind::RemotePlay {
                    if let Some(h) = host {
                        let r = network::report(&h);
                        if r.link == Link::WiFi && r.awdl_active && auto_wifi && !awdl_paused {
                            paused = network::pause_awdl_while_running();
                        }
                        report = Some(r);
                    }
                }
                (engine.start(&ep), report, paused)
            },
            |m, (r, report, paused), _| {
                if report.is_some() {
                    m.network = report;
                }
                m.awdl_paused |= paused;
                match r {
                    Ok(()) => m.is_running = true,
                    Err(e) => {
                        m.alert = Some(e.0);
                        m.is_running = false;
                    }
                }
                if m.is_running {
                    m.fps.source.clear();
                    m.fps.output.clear();
                }
                m.is_busy = false;
                m.update_keyboard_active();
            },
        );
    }

    /// Built-in synthetic source: verifies the whole pipeline without hardware.
    pub fn start_test_pattern(&mut self, cx: &mut Context<Self>) {
        let go = |m: &mut Self, cx: &mut Context<Self>| {
            m.source_kind = SourceKind::File;
            let ep = InputEndpoint { id: TEST_PATTERN_ID.into(), name: "Synthetic test pattern".into(), detail: String::new(), kind: SourceKind::File };
            if !m.endpoints.contains(&ep) {
                m.endpoints.push(ep);
            }
            m.selected_endpoint_id = Some(TEST_PATTERN_ID.into());
            m.start(cx);
        };
        if self.is_running {
            self.stop_then(cx, go);
        } else {
            go(self, cx);
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.stop_then(cx, |_, _| {});
    }

    fn stop_then(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        let Some(engine) = self.engine.clone() else { return };
        self.is_busy = true;
        self.bg(cx, move || engine.stop(), move |m, _, cx| {
            m.is_running = false;
            m.is_busy = false;
            m.update_keyboard_active();
            m.detect_game();
            then(m, cx);
        });
    }

    pub fn toggle_running(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        if self.is_running { self.stop(cx) } else { self.start(cx) }
    }

    pub fn press_ps(&self, hold: bool) {
        if let Some(e) = &self.engine {
            e.remote_play.press_ps_button(hold);
        }
    }

    // ---- Remote Play

    pub fn discover_consoles(&mut self, cx: &mut Context<Self>) {
        self.paired = keychain::all_consoles();
        // Broadcast, plus a direct query to every console seen before: some
        // networks (and macOS local-network rules) drop broadcasts.
        let mut known: Vec<String> = self.paired.iter().map(|p| p.last_host.clone()).collect();
        known.extend(native::get_strings("knownConsoleHosts"));
        known.sort();
        known.dedup();
        self.bg(
            cx,
            move || {
                let mut found: HashMap<String, DiscoveredConsole> = HashMap::new();
                let b = std::thread::spawn(|| discovery::search(None, 2.0));
                for h in &known {
                    for c in discovery::search(Some(h), 1.0) {
                        found.insert(c.host_id.clone(), c);
                    }
                }
                for c in b.join().unwrap_or_default() {
                    found.insert(c.host_id.clone(), c);
                }
                (found, known)
            },
            |m, (found, known), _| {
                let mut list: Vec<_> = found.into_values().collect();
                list.sort_by(|a, b| a.name.cmp(&b.name));
                let mut hosts: Vec<String> = list.iter().map(|c| c.host.clone()).collect();
                hosts.extend(known);
                hosts.sort();
                hosts.dedup();
                hosts.truncate(8);
                native::set_strings("knownConsoleHosts", &hosts);
                m.consoles = list;
            },
        );
    }

    /// Pairs; `done` gets the console or None (status explains).
    pub fn pair(&mut self, host: String, account: String, pin: String, cx: &mut Context<Self>, done: impl FnOnce(&mut Self, Option<PairedConsole>, &mut Context<Self>) + 'static) {
        let Some(engine) = self.engine.clone() else { return };
        self.pairing_status = Some(format!("Pairing with {host}…"));
        self.bg(cx, move || engine.remote_play.pair(&host, &account, &pin), move |m, r, cx| {
            let c = match r {
                Ok(c) => {
                    m.pairing_status = Some(format!("Paired with {}.", c.nickname));
                    m.paired = keychain::all_consoles();
                    if m.source_kind == SourceKind::RemotePlay {
                        m.refresh_endpoints(cx);
                    }
                    Some(c)
                }
                Err(e) => {
                    m.pairing_status = Some(format!("Pairing failed: {}", e.0));
                    None
                }
            };
            done(m, c, cx);
        });
    }

    pub fn check_network(&mut self, host: String, cx: &mut Context<Self>) {
        self.bg(cx, move || network::report(&host), |m, r, _| {
            if r.awdl_active {
                m.awdl_paused = false;
            }
            m.network = Some(r);
        });
    }

    /// One administrator prompt; AirDrop/Handoff return when Pixel quits.
    pub fn optimize_wifi(&mut self, cx: &mut Context<Self>) {
        self.bg(cx, network::pause_awdl_while_running, |m, ok, cx| {
            if ok {
                m.awdl_paused = true;
                m.set_auto_optimize_wifi(true, cx);
            }
            if let Some(h) = m.console_host() {
                m.check_network(h, cx);
            }
        });
    }

    /// Host of the selected or first paired console.
    pub fn console_host(&self) -> Option<String> {
        self.paired
            .iter()
            .find(|p| Some(&p.host_id) == self.selected_endpoint_id.as_ref())
            .or(self.paired.first())
            .map(|p| p.last_host.clone())
            .or_else(|| self.consoles.first().map(|c| c.host.clone()))
    }

    pub fn finish_onboarding(&mut self) {
        native::set_bool("onboarded", true);
        self.show_onboarding = false;
    }

    pub fn start_remote_play(&mut self, console: PairedConsole, cx: &mut Context<Self>) {
        self.source_kind = SourceKind::RemotePlay;
        let ep = InputEndpoint { id: console.host_id.clone(), name: console.nickname.clone(), detail: String::new(), kind: SourceKind::RemotePlay };
        if !self.endpoints.iter().any(|e| e.id == ep.id) {
            self.endpoints.insert(0, ep);
        }
        self.selected_endpoint_id = Some(console.host_id);
        self.start(cx);
        self.refresh_endpoints(cx);
    }

    pub fn unpair(&mut self, c: &PairedConsole, cx: &mut Context<Self>) {
        keychain::remove_console(&c.host_id);
        self.paired = keychain::all_consoles();
        cx.notify();
    }

    pub fn answer_login_pin(&mut self, pin: Option<String>) {
        if let Some((_, reply)) = self.login_pin_request.take() {
            let _ = reply.send(pin);
        }
    }

    // ---- PSN sign-in

    fn sign_in_finished(&mut self, kind: SignInKind, r: Result<String, String>, cx: &mut Context<Self>) {
        match (kind, r) {
            (SignInKind::AccountId, Ok(id)) => {
                if self.show_onboarding && self.onboarding.path == ObPath::RemotePlay {
                    self.forms.ob_account.update(cx, |t, cx| t.set_text(&id, cx));
                    self.onboarding.message = None;
                    self.onboarding.step = 2;
                } else {
                    self.forms.rp_account.update(cx, |t, cx| t.set_text(&id, cx));
                    self.pairing_status = Some("Account ID filled in. Enter the PIN from the PS5 and press Pair.".into());
                }
            }
            (SignInKind::AccountId, Err(e)) => {
                if self.show_onboarding {
                    self.onboarding.message = Some(format!("Sign-in failed: {e}"));
                } else {
                    self.pairing_status = Some(format!("Sign-in failed: {e}"));
                }
            }
            (SignInKind::Presence, Ok(npsso)) => self.link_psn(npsso, cx),
            (SignInKind::Presence, Err(e)) => self.alert = Some(format!("PSN sign-in failed: {e}")),
        }
    }

    /// Links PSN with an npsso token (pasted, or read by the sign-in window).
    pub fn link_psn(&mut self, npsso: String, cx: &mut Context<Self>) {
        // Accept the bare value or the whole {"npsso":"…"} reply.
        let raw = npsso.trim().to_string();
        let token = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|j| j["npsso"].as_str().map(String::from))
            .unwrap_or(raw.trim_matches('"').to_string());
        self.sign_in_working = true;
        self.sign_in_status = None;
        self.bg(cx, move || psn::link_npsso(&token), |m, r, cx| {
            m.sign_in_working = false;
            match r {
                Ok(()) => {
                    m.show_psn_link = false;
                    m.psn_linked = true;
                    m.refresh_installed(cx);
                    m.refresh_library(cx);
                }
                Err(e) => m.sign_in_status = Some(e),
            }
        });
    }

    pub fn open_sign_in(&self, kind: SignInKind) {
        let tx = self.msgs_tx.clone();
        crate::web::open_sign_in(kind, Box::new(move |r| {
            let _ = tx.send(Msg::SignIn(kind, r));
        }));
    }

    // ---- output display

    pub fn open_output_window(&mut self, cx: &mut Context<Self>) {
        if let Some(e) = &self.engine {
            self.video.open_output_window(e, self.selected_screen, self.settings.vsync, self.settings.just_in_time_rendering);
        }
        cx.notify();
    }

    pub fn close_output_window(&mut self, cx: &mut Context<Self>) {
        self.video.close_output_window();
        cx.notify();
    }

    // ---- performance test

    pub fn start_perf_test(&mut self, cx: &mut Context<Self>) {
        if matches!(self.perf, PerfPhase::Running(_)) {
            return;
        }
        let o = Options {
            prefer_apple_ai: self.settings.generator == pixel_engine::FrameGenerator::AppleAi,
            ai_upscaling: self.settings.upscaling == UpscalingMode::Ai,
            ..Default::default()
        };
        let t = match PerformanceTest::new(pixel_core::PerformanceTarget::default(), o) {
            Ok(t) => t,
            Err(e) => {
                self.perf = PerfPhase::Failed(e.to_string());
                return;
            }
        };
        self.perf_cancel = Some(t.canceller());
        self.perf = PerfPhase::Running(Progress { phase: "Starting…".into(), fraction: 0.0, current_pair_ms: 0.0 });
        let progress: Arc<std::sync::Mutex<Option<Progress>>> = Arc::default();
        let p2 = progress.clone();
        // Progress ticks are picked up by a 10 Hz timer.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let p = progress.lock().unwrap().take();
                let Ok(running) = this.update(cx, |m, cx| {
                    if let (Some(p), PerfPhase::Running(_)) = (p, &m.perf) {
                        m.perf = PerfPhase::Running(p);
                        cx.notify();
                    }
                    matches!(m.perf, PerfPhase::Running(_))
                }) else {
                    return;
                };
                if !running {
                    return;
                }
            }
        })
        .detach();
        self.bg(
            cx,
            move || {
                std::thread::spawn(move || t.run(move |p| *p2.lock().unwrap() = Some(p))).join().unwrap_or(Err(pixel_engine::perf::TestError::Cancelled))
            },
            |m, r, _| {
                m.perf_cancel = None;
                m.perf = match r {
                    Ok(r) => PerfPhase::Done(Box::new(r)),
                    Err(pixel_engine::perf::TestError::Cancelled) => PerfPhase::Idle,
                    Err(e) => PerfPhase::Failed(e.to_string()),
                };
            },
        );
    }

    pub fn cancel_perf_test(&self) {
        if let Some(c) = &self.perf_cancel {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    // ---- autopilot (test)

    /// Free-roam test driver: feeds the on-screen controller for `seconds`.
    pub fn run_autopilot(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else { return };
        if self.autopilot_running {
            return;
        }
        self.autopilot_running = true;
        eprintln!("autopilot: start {} s", seconds as i64);
        cx.spawn(async move |this, cx| {
            let start = std::time::Instant::now();
            let rp = &engine.remote_play;
            let mut phase = 0u64;
            loop {
                let Ok(go) = this.update(cx, |m, _| m.is_running && m.autopilot_running) else { return };
                if !go || start.elapsed().as_secs_f64() >= seconds {
                    break;
                }
                let t = start.elapsed().as_secs_f64();
                phase += 1;
                // 8 s cycle: run forward, pan right, run, pan left, run while turning.
                let cycle = (t as i64) % 8;
                rp.set_virtual_stick(false, if cycle >= 6 { 0.6 } else { 0.0 }, -1.0);
                let rx = match cycle {
                    2 | 3 => 0.7,
                    4 | 5 => -0.7,
                    _ => 0.0,
                };
                rp.set_virtual_stick(true, rx, 0.0);
                if phase % 3 == 0 {
                    rp.set_virtual(pixel_input::gamepad::PadButton::Cross, true);
                }
                cx.background_executor().timer(Duration::from_millis(120)).await;
                rp.set_virtual(pixel_input::gamepad::PadButton::Cross, false);
                cx.background_executor().timer(Duration::from_millis(130)).await;
                if phase % 40 == 0 {
                    eprintln!("autopilot: t={t:.0} s");
                }
            }
            rp.set_virtual_stick(false, 0.0, 0.0);
            rp.set_virtual_stick(true, 0.0, 0.0);
            rp.set_virtual(pixel_input::gamepad::PadButton::Cross, false);
            eprintln!("autopilot: stop");
            let _ = this.update(cx, |m, cx| {
                m.autopilot_running = false;
                cx.notify();
            });
        })
        .detach();
    }
}
