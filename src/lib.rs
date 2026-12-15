//! Muonium Player for Horizon: a local music player in the game.
//!
//! It scans a folder for MP3, FLAC, OGG and WAV files, decodes a track on a worker
//! thread, plays it through Horizon's own PCM sound API, shows a compact HUD and a
//! full player screen with a playlist, progress, volume, shuffle/repeat and LRC
//! lyrics (line timestamps and enhanced per-word timing), and shows cover art found
//! beside the audio file through a dynamic texture.
mod audio;
mod library;
mod lrc;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard};

use audio::{AudioData, LoadedTrack};
use library::TrackInfo;

use mod_api::{
    ClientHost, ClientTickPostEvent, Command, CommandEvent, ConfigPath, Corner, DrawContext, Flow,
    Hooks, Identifier, KeyConflictContext, KeyRegistration, RegisterClientCommandsEvent, Registrar,
    RegistrationContext, RenderGuiPostEvent, ScreenKeyPressedPreEvent,
    ScreenMouseButtonPressedPreEvent, ScreenMouseButtonReleasedPreEvent, ScreenMouseDraggedPreEvent,
    ScreenMouseScrolledPreEvent, ScreenRenderPostEvent, SettingSpec, SoundPlay, SoundRef,
    SoundSource, SoundState, Text,
};

/// The mod id: its settings folder, namespace and key mapping owner.
pub const ID: &str = "muonium_horizon";
const TRACK_SOUND: &str = "muonium_horizon:track";
const COVER_ID: &str = "muonium_horizon:cover";
const DEFAULT_VOLUME: f32 = 0.7;

const CORNERS: [(Corner, &str); 4] = [
    (Corner::TopLeft, "top_left"),
    (Corner::TopRight, "top_right"),
    (Corner::BottomLeft, "bottom_left"),
    (Corner::BottomRight, "bottom_right"),
];

const HUD_W: f32 = 196.0;
const HUD_H: f32 = 44.0;
const ACCENT: u32 = 0xFF5C_C8FF;
const ACCENT_SOFT: u32 = 0xFFB8_E8FF;
const INK: u32 = 0xFFFF_FFFF;
const MUTED: u32 = 0xFF9A_A7BD;
const DIM: u32 = 0xFF6B_7690;

/// The settings the player picks on Muonium Player's page in Options > Mods.
pub fn settings() -> [SettingSpec; 5] {
    [
        SettingSpec::toggle("hud", "muonium_horizon.setting.hud", true)
            .tooltip("muonium_horizon.setting.hud.tooltip"),
        SettingSpec::choice(
            "hud_corner",
            "muonium_horizon.setting.hud_corner",
            CORNERS.map(|(_, name)| format!("muonium_horizon.corner.{name}")),
            2,
        )
        .tooltip("muonium_horizon.setting.hud_corner.tooltip"),
        SettingSpec::range("volume", "muonium_horizon.setting.volume", 0.0, 1.0, 0.01, DEFAULT_VOLUME as f64)
            .tooltip("muonium_horizon.setting.volume.tooltip"),
        SettingSpec::toggle("show_lyrics", "muonium_horizon.setting.show_lyrics", true)
            .tooltip("muonium_horizon.setting.show_lyrics.tooltip"),
        SettingSpec::toggle(
            "pause_vanilla_music",
            "muonium_horizon.setting.pause_vanilla_music",
            true,
        )
        .tooltip("muonium_horizon.setting.pause_vanilla_music.tooltip"),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "R:OFF",
            Self::All => "R:ALL",
            Self::One => "R:ONE",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Stopped,
    Loading,
    Playing,
    Paused,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Stopped => "STOPPED",
            Self::Loading => "LOADING",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Prev,
    PlayPause,
    Next,
    Stop,
    Shuffle,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Button(Button),
    Seek,
    Volume,
    Track(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Seek,
    Volume,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Button(Button),
    SeekFraction(f32),
    SetVolume(f32),
    PlayIndex(usize),
    SeekRelative(i64),
    ToggleSetting(&'static str),
}

#[derive(Clone, Debug)]
struct HitBox {
    rect: [f32; 4],
    hit: Hit,
}

#[derive(Clone, Debug, Default)]
struct ScreenLayout {
    panel: [f32; 4],
    hits: Vec<HitBox>,
    seek: [f32; 4],
    volume: [f32; 4],
    playlist: [f32; 4],
}

struct State {
    initialized: bool,
    was_in_world: bool,
    tracks: Vec<TrackInfo>,
    music_dir: PathBuf,
    current: Option<usize>,
    status: Status,
    sound: Option<SoundRef>,
    audio: Option<Arc<AudioData>>,
    duration_ms: u64,
    base_ms: u64,
    started_at: Option<u64>,
    game_paused: bool,
    volume: f32,
    applied_volume: f32,
    shuffle: bool,
    repeat: RepeatMode,
    lyrics: Option<lrc::Lyrics>,
    cover_uploaded: bool,
    cover_dims: (u32, u32),
    free_cover_requested: bool,
    playlist_scroll: usize,
    load_generation: u64,
    msg: Option<String>,
    layout: Option<ScreenLayout>,
    dragging: Option<Drag>,
    vanilla_music_paused: bool,
    pending: Vec<Action>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            initialized: false,
            was_in_world: false,
            tracks: Vec::new(),
            music_dir: PathBuf::new(),
            current: None,
            status: Status::Stopped,
            sound: None,
            audio: None,
            duration_ms: 0,
            base_ms: 0,
            started_at: None,
            game_paused: false,
            volume: DEFAULT_VOLUME,
            applied_volume: -1.0,
            shuffle: false,
            repeat: RepeatMode::Off,
            lyrics: None,
            cover_uploaded: false,
            cover_dims: (0, 0),
            free_cover_requested: false,
            playlist_scroll: 0,
            load_generation: 0,
            msg: None,
            layout: None,
            dragging: None,
            vanilla_music_paused: false,
            pending: Vec::new(),
        }
    }
}

struct LoadMessage {
    generation: u64,
    result: Result<LoadedTrack, String>,
}

struct Mod {
    state: Mutex<State>,
    tx: Sender<LoadMessage>,
    rx: Mutex<Receiver<LoadMessage>>,
    generation: AtomicU64,
}

impl Default for Mod {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            state: Mutex::new(State::default()),
            tx,
            rx: Mutex::new(rx),
            generation: AtomicU64::new(0),
        }
    }
}

fn position_ms(state: &State, now: u64) -> u64 {
    let pos = match state.status {
        Status::Playing => match state.started_at {
            Some(started) => state.base_ms.saturating_add(now.saturating_sub(started)),
            None => state.base_ms,
        },
        _ => state.base_ms,
    };
    if state.duration_ms > 0 {
        pos.min(state.duration_ms)
    } else {
        0
    }
}

fn current_meta(state: &State) -> (String, String, String) {
    match state.current.and_then(|i| state.tracks.get(i)) {
        Some(track) => track.meta_with_lyrics(state.lyrics.as_ref()),
        None => ("Nothing playing".to_owned(), String::new(), String::new()),
    }
}

fn lyric_at<'a>(state: &'a State, now: u64) -> (Option<&'a lrc::LyricLine>, Option<&'a lrc::LyricLine>) {
    let Some(lyrics) = state.lyrics.as_ref() else {
        return (None, None);
    };
    let pos = position_ms(state, now);
    match lrc::current_line(&lyrics.lines, pos) {
        Some(i) => (
            lyrics.lines.get(i),
            lyrics.lines.get(i + 1),
        ),
        None => (None, lyrics.lines.first()),
    }
}

fn fmt_time(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn contains(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] <= rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] <= rect[1] + rect[3]
}

fn fraction(rect: [f32; 4], x: f32) -> f32 {
    if rect[2] <= 0.0 {
        0.0
    } else {
        ((x - rect[0]) / rect[2]).clamp(0.0, 1.0)
    }
}

fn hit_test(layout: &ScreenLayout, point: [f32; 2]) -> Option<Hit> {
    layout
        .hits
        .iter()
        .rev()
        .find(|hit| contains(hit.rect, point))
        .map(|hit| hit.hit)
}

fn truncate(draw: &dyn DrawContext, text: &str, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if draw.text_width(text) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "...";
    let ellipsis_width = draw.text_width(ellipsis);
    let mut out = String::new();
    for ch in text.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);
        if draw.text_width(&candidate) + ellipsis_width > max_width {
            break;
        }
        out = candidate;
    }
    out.push_str(ellipsis);
    out
}

fn random_index(len: usize, seed: u64) -> usize {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    if len == 0 {
        0
    } else {
        (x % len as u64) as usize
    }
}

fn reply(host: &mut dyn ClientHost, line: impl Into<String>) {
    let _ = host.chat_line(Text::literal(line.into()));
}

impl Mod {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The music folder stored in the mod's data files, else `<instance>/muonium-music`.
    fn music_dir(&self, host: &dyn ClientHost) -> PathBuf {
        if let Ok(path) = ConfigPath::new("music_dir.txt")
            && let Ok(bytes) = host.data_files().read(&path)
        {
            let text = String::from_utf8_lossy(&bytes).trim().to_owned();
            if !text.is_empty() {
                return PathBuf::from(text);
            }
        }
        let stored = { self.state().music_dir.clone() };
        if !stored.as_os_str().is_empty() {
            return stored;
        }
        host.instance_dir().join("muonium-music")
    }

    fn rescan(&self, host: &mut dyn ClientHost, path: Option<PathBuf>) {
        let dir = match path {
            Some(path) => {
                if let Ok(config_path) = ConfigPath::new("music_dir.txt") {
                    let _ = host.data_files().write(&config_path, path.to_string_lossy().as_bytes());
                }
                path
            }
            None => self.music_dir(&*host),
        };
        let tracks = library::scan_library(&dir);
        let count = tracks.len();
        let old_path = {
            let state = self.state();
            state
                .current
                .and_then(|i| state.tracks.get(i))
                .map(|track| track.path.clone())
        };
        {
            let mut state = self.state();
            state.music_dir = dir.clone();
            state.tracks = tracks;
            state.current = old_path.and_then(|path| state.tracks.iter().position(|t| t.path == path));
            state.playlist_scroll = 0;
            state.msg = None;
        }
        reply(
            host,
            format!("Music: scanned {count} track(s) in {}", dir.display()),
        );
    }

    fn play_index(&self, host: &dyn ClientHost, index: usize) {
        let Some(track) = self.state().tracks.get(index).cloned() else {
            return;
        };
        let old = { self.state().sound.take() };
        if let Some(old) = old {
            let _ = old.stop(host);
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut state = self.state();
            state.current = Some(index);
            state.status = Status::Loading;
            state.audio = None;
            state.duration_ms = 0;
            state.base_ms = 0;
            state.started_at = None;
            state.game_paused = false;
            state.lyrics = None;
            state.cover_uploaded = false;
            state.free_cover_requested = true;
            state.load_generation = generation;
            state.msg = Some(format!("Loading: {}", track.display_line()));
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = audio::load_track(&track);
            let _ = tx.send(LoadMessage {
                generation,
                result,
            });
        });
    }

    fn start_playback(&self, host: &dyn ClientHost, position: u64) {
        let (audio, volume) = {
            let state = self.state();
            let Some(audio) = state.audio.clone() else {
                return;
            };
            (audio, state.volume)
        };
        let frames = audio.frames();
        if frames == 0 {
            return;
        }
        let pos = position.min(audio.duration_ms);
        let start_frame = ((pos as u128 * audio.rate as u128) / 1000)
            .min(frames.saturating_sub(1) as u128) as u32;
        let old = { self.state().sound.take() };
        if let Some(old) = old {
            let _ = old.stop(host);
        }
        let mut play = SoundPlay::ui(TRACK_SOUND).with_volume(volume.clamp(0.0, 1.0));
        play.source = SoundSource::Master;
        play.relative = true;
        let sound = host.play_local_pcm(
            &play,
            &audio.samples,
            audio.rate,
            audio.channels,
            start_frame,
            0,
        );
        let now = host.millis();
        let mut state = self.state();
        match sound {
            Some(sound) => {
                state.sound = Some(sound);
                state.status = Status::Playing;
                state.base_ms = pos;
                state.started_at = Some(now);
                state.game_paused = false;
                state.applied_volume = volume;
                state.msg = None;
            }
            None => {
                state.status = Status::Stopped;
                state.sound = None;
                state.msg = Some("Could not play audio".into());
            }
        }
    }

    fn pause(&self, host: &dyn ClientHost) {
        let now = host.millis();
        let sound = {
            let mut state = self.state();
            if state.status != Status::Playing {
                return;
            }
            let pos = position_ms(&state, now);
            state.base_ms = pos;
            state.started_at = None;
            state.status = Status::Paused;
            state.sound.take()
        };
        if let Some(sound) = sound {
            let _ = sound.stop(host);
        }
    }

    fn resume(&self, host: &dyn ClientHost) {
        let status = self.state().status;
        match status {
            Status::Paused => {
                let pos = self.state().base_ms;
                self.start_playback(host, pos);
            }
            Status::Stopped => {
                let idx = {
                    let state = self.state();
                    state
                        .current
                        .or_else(|| (!state.tracks.is_empty()).then_some(0))
                };
                let replay = {
                    let state = self.state();
                    state.audio.is_some() && state.current == idx
                };
                if let Some(index) = idx {
                    if replay {
                        self.start_playback(host, 0);
                    } else {
                        self.play_index(host, index);
                    }
                }
            }
            _ => {}
        }
    }

    fn toggle_play_pause(&self, host: &dyn ClientHost) {
        let status = self.state().status;
        match status {
            Status::Playing => self.pause(host),
            Status::Paused | Status::Stopped => self.resume(host),
            Status::Loading => {}
        }
    }

    fn stop_playback(&self, host: &dyn ClientHost) {
        let sound = {
            let mut state = self.state();
            state.status = Status::Stopped;
            state.base_ms = 0;
            state.started_at = None;
            state.sound.take()
        };
        if let Some(sound) = sound {
            let _ = sound.stop(host);
        }
    }

    fn seek_to(&self, host: &dyn ClientHost, ms: u64) {
        let (status, duration) = {
            let state = self.state();
            (state.status, state.duration_ms)
        };
        let target = if duration > 0 { ms.min(duration) } else { 0 };
        if status == Status::Playing {
            self.start_playback(host, target);
        } else {
            self.state().base_ms = target;
        }
    }

    fn seek_relative(&self, host: &dyn ClientHost, delta_ms: i64) {
        let now = host.millis();
        let pos = {
            let state = self.state();
            position_ms(&state, now) as i64
        };
        let target = (pos + delta_ms).max(0) as u64;
        self.seek_to(host, target);
    }

    fn next_track(&self, host: &dyn ClientHost, auto: bool) {
        let (len, current, shuffle, repeat) = {
            let state = self.state();
            (state.tracks.len(), state.current, state.shuffle, state.repeat)
        };
        if len == 0 {
            return;
        }
        let current = current.unwrap_or(0).min(len - 1);
        let next = if shuffle && len > 1 {
            let seed = host.millis()
                ^ (self.generation.load(Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut i = random_index(len, seed);
            if i == current {
                i = (i + 1) % len;
            }
            i
        } else if current + 1 < len {
            current + 1
        } else {
            match repeat {
                RepeatMode::All => 0,
                RepeatMode::One => current,
                RepeatMode::Off => {
                    self.stop_playback(host);
                    return;
                }
            }
        };
        if auto && repeat == RepeatMode::One {
            self.start_playback(host, 0);
        } else {
            self.play_index(host, next);
        }
    }

    fn prev_track(&self, host: &dyn ClientHost) {
        let now = host.millis();
        let (pos, len, current, shuffle, repeat) = {
            let state = self.state();
            (
                position_ms(&state, now),
                state.tracks.len(),
                state.current,
                state.shuffle,
                state.repeat,
            )
        };
        if pos > 3000 {
            self.start_playback(host, 0);
            return;
        }
        if len == 0 {
            return;
        }
        let current = current.unwrap_or(0).min(len - 1);
        let prev = if shuffle && len > 1 {
            let seed = host.millis()
                ^ (self.generation.load(Ordering::Relaxed).wrapping_mul(0x517C_C1B7_2722_0A95));
            let mut i = random_index(len, seed);
            if i == current {
                i = (i + len - 1) % len;
            }
            i
        } else if current > 0 {
            current - 1
        } else if repeat == RepeatMode::All {
            len - 1
        } else {
            0
        };
        if prev == current {
            self.start_playback(host, 0);
        } else {
            self.play_index(host, prev);
        }
    }

    fn set_volume(&self, host: &dyn ClientHost, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        host.set_setting(ID, "volume", &format!("{volume:.2}"));
        let sound = {
            let mut state = self.state();
            state.volume = volume;
            state.applied_volume = volume;
            state.sound
        };
        if let Some(sound) = sound {
            let _ = sound.fade(host, volume, 4);
        }
    }

    fn set_toggle_setting(&self, host: &dyn ClientHost, key: &str, value: bool) {
        host.set_setting(ID, key, if value { "true" } else { "false" });
    }

    fn perform(&self, host: &dyn ClientHost, action: Action) {
        match action {
            Action::Button(Button::Prev) => self.prev_track(host),
            Action::Button(Button::PlayPause) => self.toggle_play_pause(host),
            Action::Button(Button::Next) => self.next_track(host, false),
            Action::Button(Button::Stop) => self.stop_playback(host),
            Action::Button(Button::Shuffle) => {
                let mut state = self.state();
                state.shuffle = !state.shuffle;
            }
            Action::Button(Button::Repeat) => {
                let mut state = self.state();
                state.repeat = state.repeat.next();
            }
            Action::SeekFraction(value) => {
                let duration = self.state().duration_ms;
                self.seek_to(host, (duration as f64 * value as f64) as u64);
            }
            Action::SetVolume(value) => self.set_volume(host, value),
            Action::PlayIndex(index) => self.play_index(host, index),
            Action::SeekRelative(delta) => self.seek_relative(host, delta),
            Action::ToggleSetting(key) => {
                let current = match key {
                    "hud" => host.setting_bool("hud").unwrap_or(true),
                    "show_lyrics" => host.setting_bool("show_lyrics").unwrap_or(true),
                    _ => true,
                };
                self.set_toggle_setting(host, key, !current);
            }
        }
    }

    /// Queues a host-touching action from a read-only screen hook; `tick` runs it with the
    /// mutable client host on the next client tick.
    fn queue(&self, action: Action) {
        self.state().pending.push(action);
    }

    fn handle_command(&self, host: &mut dyn ClientHost, command: &str) -> bool {
        let mut parts = command.split_whitespace();
        let Some(name) = parts.next() else {
            return false;
        };
        if name != "music" {
            return false;
        }
        if !host.on(ID) {
            return false;
        }
        let sub = parts.next().unwrap_or("help").to_ascii_lowercase();
        let rest: Vec<&str> = parts.collect();
        match sub.as_str() {
            "open" => {
                if !host.mod_screen_open(ID) {
                    reply(host, "Music: the player screen cannot open now");
                }
            }
            "play" => {
                if rest.is_empty() {
                    let idx = {
                        let state = self.state();
                        state.current.or_else(|| (!state.tracks.is_empty()).then_some(0))
                    };
                    match idx {
                        Some(index) => self.play_index(&*host, index),
                        None => reply(host, "Music: the library is empty; run /music scan"),
                    }
                } else {
                    let target = rest.join(" ");
                    let parsed = target
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n >= 1)
                        .map(|n| n - 1);
                    let idx = {
                        let state = self.state();
                        match parsed {
                            Some(index) if index < state.tracks.len() => Some(index),
                            _ => {
                                let needle = target.to_ascii_lowercase();
                                state.tracks.iter().position(|track| {
                                    let name = track.display_line().to_ascii_lowercase();
                                    name.contains(&needle)
                                })
                            }
                        }
                    };
                    match idx {
                        Some(index) => self.play_index(&*host, index),
                        None => reply(host, format!("Music: no track matches '{target}'")),
                    }
                }
            }
            "list" => {
                let page = rest.first().and_then(|p| p.parse::<usize>().ok()).unwrap_or(1).max(1);
                let (lines, total) = {
                    let state = self.state();
                    let total = state.tracks.len();
                    let start = (page - 1) * 10;
                    let lines: Vec<String> = state
                        .tracks
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(10)
                        .map(|(i, track)| format!("{}. {}", i + 1, track.display_line()))
                        .collect();
                    (lines, total)
                };
                if total == 0 {
                    reply(host, "Music: the library is empty; run /music scan");
                } else if lines.is_empty() {
                    reply(host, format!("Music: no tracks on page {page} (of {} pages)", total.div_ceil(10)));
                } else {
                    reply(host, format!("Music library, page {page} of {}:", total.div_ceil(10)));
                    for line in lines {
                        reply(host, format!("  {line}"));
                    }
                }
            }
            "scan" | "rescan" => {
                let path = if rest.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(rest.join(" ")))
                };
        self.rescan(host, path);
            }
            "pause" => {
                self.pause(&*host);
                let status = self.state().status.label().to_ascii_lowercase();
                reply(host, format!("Music: {status}"));
            }
            "resume" => {
                self.resume(&*host);
                let status = self.state().status.label().to_ascii_lowercase();
                reply(host, format!("Music: {status}"));
            }
            "toggle" => {
                self.toggle_play_pause(&*host);
                let status = self.state().status.label().to_ascii_lowercase();
                reply(host, format!("Music: {status}"));
            }
            "stop" => {
                self.stop_playback(&*host);
                reply(host, "Music: stopped");
            }
            "next" => self.next_track(&*host, false),
            "prev" | "previous" => self.prev_track(&*host),
            "seek" => match rest.first().and_then(|s| s.parse::<f32>().ok()) {
                Some(seconds) => {
                    self.seek_to(&*host, (seconds.max(0.0) * 1000.0) as u64);
                    reply(host, format!("Music: seek {:.1}s", seconds.max(0.0)));
                }
                None => reply(host, "Music: usage /music seek <seconds>"),
            },
            "volume" | "vol" => match rest.first().and_then(|s| s.parse::<f32>().ok()) {
                Some(value) => {
                    let fraction = if value > 1.0 { value / 100.0 } else { value };
                    self.set_volume(&*host, fraction);
                    reply(
                        host,
                        format!("Music: volume {}%", (fraction.clamp(0.0, 1.0) * 100.0).round() as i32),
                    );
                }
                None => reply(host, "Music: usage /music volume <0-100>"),
            },
            "shuffle" => {
                let current = self.state().shuffle;
                let value = match rest.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("on") | Some("true") | Some("1") => true,
                    Some("off") | Some("false") | Some("0") => false,
                    _ => !current,
                };
                self.state().shuffle = value;
                reply(host, format!("Music: shuffle {}", if value { "on" } else { "off" }));
            }
            "repeat" => {
                let value = match rest.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("off") | Some("0") => RepeatMode::Off,
                    Some("all") | Some("1") => RepeatMode::All,
                    Some("one") | Some("single") | Some("2") => RepeatMode::One,
                    _ => self.state().repeat.next(),
                };
                self.state().repeat = value;
                reply(host, format!("Music: repeat {}", value.label()));
            }
            "lyrics" => {
                let current = host.setting_bool("show_lyrics").unwrap_or(true);
                self.set_toggle_setting(&*host, "show_lyrics", !current);
                reply(
                    host,
                    format!("Music: lyrics HUD {}", if current { "off" } else { "on" }),
                );
            }
            "hud" => {
                let current = host.setting_bool("hud").unwrap_or(true);
                self.set_toggle_setting(&*host, "hud", !current);
                reply(host, format!("Music: HUD {}", if current { "off" } else { "on" }));
            }
            "status" => {
                let now = host.millis();
                let lines: Vec<String> = {
                    let state = self.state();
                    let (title, artist, _) = current_meta(&state);
                    let pos = position_ms(&state, now);
                    let mut lines = vec![
                        format!(
                            "Music: {} - {} ({} / {})",
                            state.status.label(),
                            if artist.is_empty() { title } else { format!("{title} - {artist}") },
                            fmt_time(pos),
                            fmt_time(state.duration_ms)
                        ),
                        format!(
                            "  volume {}%  shuffle {}  repeat {}  library {}  lyrics {}",
                            (state.volume * 100.0).round() as i32,
                            if state.shuffle { "on" } else { "off" },
                            state.repeat.label(),
                            state.tracks.len(),
                            if state.lyrics.is_some() { "loaded" } else { "none" }
                        ),
                    ];
                    if let Some(msg) = &state.msg {
                        lines.push(format!("  {msg}"));
                    }
                    lines
                };
                for line in lines {
                    reply(host, line);
                }
            }
            _ => {
                for line in [
                    "Music player commands:",
                    "  /music open | play [number|text] | pause | resume | toggle | stop | next | prev",
                    "  /music list [page] | scan [folder] | seek <seconds> | volume <0-100>",
                    "  /music shuffle [on|off] | repeat [off|all|one] | hud | lyrics | status",
                ] {
                    reply(host, line);
                }
            }
        }
        true
    }

    fn tick(&self, host: &mut dyn ClientHost) {
        if !host.on(ID) {
            return;
        }
        loop {
            let action = {
                let mut state = self.state();
                if state.pending.is_empty() {
                    None
                } else {
                    Some(state.pending.remove(0))
                }
            };
            let Some(action) = action else {
                break;
            };
            self.perform(&*host, action);
        }
        let in_world = host.local_player().is_some();
        let now = host.millis();
        let was_in_world = self.state().was_in_world;
        if was_in_world && !in_world {
            let (sound, free_cover) = {
                let mut state = self.state();
                state.was_in_world = false;
                let free_cover = state.cover_uploaded;
                state.cover_uploaded = false;
                state.status = Status::Stopped;
                state.started_at = None;
                state.base_ms = 0;
                state.audio = None;
                state.lyrics = None;
                state.duration_ms = 0;
                state.msg = None;
                (state.sound.take(), free_cover)
            };
            if let Some(sound) = sound {
                let _ = sound.stop(host);
            }
            if free_cover && let Ok(id) = Identifier::parse(COVER_ID) {
                let _ = host.free_dynamic_texture(&id);
            }
            self.state().free_cover_requested = false;
        }
        if in_world && !was_in_world {
            self.state().was_in_world = true;
        }

        if in_world {
            let need_init = !self.state().initialized;
            if need_init {
                let dir = self.music_dir(&*host);
                let tracks = library::scan_library(&dir);
                let mut state = self.state();
                state.music_dir = dir;
                state.tracks = tracks;
                state.initialized = true;
                state.playlist_scroll = 0;
            }
            if host.consume_click(ID, "open") {
                host.mod_screen_open(ID);
            }
            if host.consume_click(ID, "toggle") {
                self.toggle_play_pause(&*host);
            }
            if host.consume_click(ID, "next") {
                self.next_track(&*host, false);
            }
            if host.consume_click(ID, "prev") {
                self.prev_track(&*host);
            }
            if host.consume_click(ID, "hud") {
                let shown = host.setting_bool("hud").unwrap_or(true);
                self.set_toggle_setting(&*host, "hud", !shown);
            }
        }

        let volume = host.setting_f64("volume").unwrap_or(DEFAULT_VOLUME as f64) as f32;
        let pause_vanilla = host.setting_bool("pause_vanilla_music").unwrap_or(true);
        {
            let mut state = self.state();
            state.volume = volume.clamp(0.0, 1.0);
        }

        let free_requested = {
            let mut state = self.state();
            std::mem::take(&mut state.free_cover_requested)
        };
        if free_requested && let Ok(id) = Identifier::parse(COVER_ID) {
            let _ = host.free_dynamic_texture(&id);
        }

        let messages: Vec<LoadMessage> = {
            let rx = self.rx.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            rx.try_iter().collect()
        };
        for message in messages {
            if self.state().load_generation != message.generation {
                continue;
            }
            match message.result {
                Ok(loaded) => {
                    let had_cover = self.state().cover_uploaded;
                    if had_cover && let Ok(id) = Identifier::parse(COVER_ID) {
                        let _ = host.free_dynamic_texture(&id);
                    }
                    let mut uploaded = false;
                    let mut dims = (0u32, 0u32);
                    if let Some(cover) = &loaded.cover
                        && let Ok(id) = Identifier::parse(COVER_ID)
                        && host
                            .create_dynamic_texture(&id, cover.width, cover.height, &cover.rgba)
                            .is_ok()
                    {
                        uploaded = true;
                        dims = (cover.width, cover.height);
                    }
                    {
                        let mut state = self.state();
                        let duration = loaded.audio.duration_ms;
                        state.audio = Some(Arc::new(loaded.audio));
                        state.duration_ms = duration;
                        state.lyrics = loaded.lyrics;
                        state.cover_uploaded = uploaded;
                        state.cover_dims = dims;
                        state.msg = None;
                    }
                    self.start_playback(&*host, 0);
                }
                Err(error) => {
                    let name = {
                        let mut state = self.state();
                        state.status = Status::Stopped;
                        state.audio = None;
                        state.base_ms = 0;
                        state.started_at = None;
                        state.msg = Some(format!("Failed: {error}"));
                        state
                            .current
                            .and_then(|i| state.tracks.get(i))
                            .map(|track| track.display_line())
                            .unwrap_or_default()
                    };
                    reply(host, format!("Music: could not play {name}: {error}"));
                }
            }
        }

        let (sound, applied) = {
            let state = self.state();
            (state.sound, state.applied_volume)
        };
        if let Some(sound) = sound
            && (volume - applied).abs() > 0.005
        {
            let _ = sound.fade(host, volume, 4);
            {
                let mut state = self.state();
                state.applied_volume = volume;
            }
        }

        let paused_screen = host
            .observed_screen_id()
            .is_some_and(|id| id.id == "paused");
        {
            let mut state = self.state();
            if paused_screen != state.game_paused {
                if state.status == Status::Playing {
                    if paused_screen {
                        let pos = position_ms(&state, now);
                        state.base_ms = pos;
                        state.started_at = None;
                    } else {
                        state.started_at = Some(now);
                    }
                }
                state.game_paused = paused_screen;
            }
        }

        let (status, game_paused, sound, repeat) = {
            let state = self.state();
            (state.status, state.game_paused, state.sound, state.repeat)
        };
        if in_world && status == Status::Playing && !game_paused {
            if let Some(sound) = sound
                && matches!(sound.state(host), Some(SoundState::Stopped))
            {
                if repeat == RepeatMode::One {
                    self.start_playback(&*host, 0);
                } else {
                    self.next_track(&*host, true);
                }
            }
        }

        if host.mod_screen() != Some(ID) {
            let mut state = self.state();
            state.layout = None;
            state.dragging = None;
        }

        let active = {
            let state = self.state();
            matches!(state.status, Status::Playing | Status::Paused | Status::Loading)
                && state.current.is_some()
                && in_world
        };
        let desired = pause_vanilla && active;
        let current_paused = self.state().vanilla_music_paused;
        if desired != current_paused {
            host.sound_source_pause(SoundSource::Music, desired);
            self.state().vanilla_music_paused = desired;
        }
    }

    fn render_hud(&self, host: &dyn ClientHost, draw: &mut dyn DrawContext, corner: Corner, show_lyrics: bool) {
        let now = host.millis();
        struct HudView {
            title: String,
            subtitle: String,
            pos: u64,
            duration: u64,
            cover: bool,
            cover_dims: (u32, u32),
            lyric: Option<String>,
        }
        let view = {
            let state = self.state();
            let (title, artist, _) = current_meta(&state);
            let status = state.status.label();
            let subtitle = if artist.is_empty() {
                status.to_owned()
            } else {
                format!("{artist} - {status}")
            };
            let lyric = lyric_at(&state, now).0.map(|line| line.text.clone()).filter(|t| !t.is_empty());
            HudView {
                title,
                subtitle,
                pos: position_ms(&state, now),
                duration: state.duration_ms,
                cover: state.cover_uploaded,
                cover_dims: state.cover_dims,
                lyric,
            }
        };
        let [w, h] = draw.size();
        // Leave the hotbar clear when the box sits at the bottom.
        let (x, y) = match corner {
            Corner::TopLeft => (8.0, 8.0),
            Corner::TopRight => (w - HUD_W - 8.0, 8.0),
            Corner::BottomLeft => (8.0, h - HUD_H - 40.0),
            Corner::BottomRight => (w - HUD_W - 8.0, h - HUD_H - 40.0),
        };
        draw.fill([x, y, HUD_W, HUD_H], 0xD014_1822);
        draw.fill([x, y, 2.0, HUD_H], ACCENT);
        let mut text_x = x + 8.0;
        if view.cover && view.cover_dims.0 > 0 && view.cover_dims.1 > 0 {
            draw.sprite(
                COVER_ID,
                [0.0, 0.0, view.cover_dims.0 as f32, view.cover_dims.1 as f32],
                [x + 6.0, y + 5.0, 34.0, 34.0],
                None,
            );
            text_x = x + 44.0;
        }
        let max_text = x + HUD_W - text_x - 6.0;
        let title = truncate(draw, &view.title, max_text);
        draw.text(&title, [text_x, y + 5.0], INK, false);
        let subtitle = truncate(draw, &view.subtitle, max_text);
        draw.text(&subtitle, [text_x, y + 15.0], MUTED, false);
        let frac = if view.duration > 0 {
            (view.pos as f32 / view.duration as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar_x = x + 8.0;
        let bar_y = y + 28.0;
        let bar_w = HUD_W - 16.0;
        draw.fill([bar_x, bar_y, bar_w, 3.0], 0x33FF_FFFF);
        draw.fill([bar_x, bar_y, bar_w * frac, 3.0], ACCENT);
        let time = format!("{} / {}", fmt_time(view.pos), fmt_time(view.duration));
        draw.text(&time, [bar_x, bar_y + 5.0], 0xFFB8_C4D9, false);
        if show_lyrics && let Some(line) = view.lyric {
            let text = truncate(draw, &line, (w - 32.0).max(40.0));
            let width = draw.text_width(&text);
            let lx = (w - width) / 2.0;
            let ly = h - 34.0;
            draw.fill([lx - 6.0, ly - 2.0, width + 12.0, 12.0], 0x6600_0000);
            draw.text(&text, [lx, ly], ACCENT_SOFT, true);
        }
    }

    fn draw_player_screen(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>, show_lyrics: bool) {
        let now = host.millis();
        let mouse = event.screen.mouse;
        let draw = &mut *event.draw;
        let [w, h] = draw.size();
        let pw = (w - 16.0).clamp(320.0, 680.0);
        let ph = (h - 16.0).clamp(200.0, 470.0);
        let px = ((w - pw) / 2.0).floor();
        let py = ((h - ph) / 2.0).floor();
        let compact = ph < 330.0;
        let header_h = 24.0;
        let art = if compact { 64.0 } else { 96.0 };
        let top = py + header_h;
        let cover_x = px + 12.0;
        let cover_y = top + 4.0;
        let tx = cover_x + art + 10.0;
        let maxw = (px + pw - tx - 12.0).max(20.0);
        let seek_y = top + art + 12.0;
        let time_y = seek_y + 7.0;
        let cy = seek_y + 24.0;
        let bh = 18.0;
        let pl_top = cy + bh + 6.0;
        let pl_rect = [px + 12.0, pl_top, pw - 24.0, (py + ph - 8.0 - pl_top).max(0.0)];
        let row_h = 12.0;
        let row_start = pl_top + 12.0;
        let visible_rows = (((pl_rect[1] + pl_rect[3] - row_start) / row_h).floor()).max(0.0) as usize;

        struct ScreenSnap {
            status: Status,
            title: String,
            artist: String,
            album: String,
            pos: u64,
            duration: u64,
            volume: f32,
            shuffle: bool,
            repeat: RepeatMode,
            cover: bool,
            cover_dims: (u32, u32),
            current: Option<usize>,
            tracks_len: usize,
            scroll: usize,
            visible_tracks: Vec<(usize, String)>,
            lyrics_prev: Option<String>,
            lyrics_current: Option<String>,
            lyrics_next: Option<String>,
            current_words: Vec<lrc::LyricWord>,
            has_lyrics: bool,
        }

        let snap = {
            let state = self.state();
            let (title, artist, album) = current_meta(&state);
            let pos = position_ms(&state, now);
            let mut scroll = state.playlist_scroll;
            if visible_rows > 0 {
                if let Some(current) = state.current {
                    if current >= scroll + visible_rows {
                        scroll = current + 1 - visible_rows;
                    }
                    if current < scroll {
                        scroll = current;
                    }
                }
                scroll = scroll.min(state.tracks.len().saturating_sub(visible_rows));
            } else {
                scroll = 0;
            }
            let visible_tracks = if visible_rows > 0 {
                (scroll..(scroll + visible_rows).min(state.tracks.len()))
                    .map(|index| {
                        let (title, artist, _) = state.tracks[index].meta_with_lyrics(None);
                        let line = if artist.is_empty() {
                            title
                        } else {
                            format!("{title} - {artist}")
                        };
                        (index, line)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let (cur, next) = lyric_at(&state, now);
            let prev = state.lyrics.as_ref().and_then(|lyrics| {
                let current = lrc::current_line(&lyrics.lines, pos)?;
                current.checked_sub(1).and_then(|i| lyrics.lines.get(i))
            });
            let current_words = cur.map(|line| line.words.clone()).unwrap_or_default();
            ScreenSnap {
                status: state.status,
                title,
                artist,
                album,
                pos,
                duration: state.duration_ms,
                volume: state.volume,
                shuffle: state.shuffle,
                repeat: state.repeat,
                cover: state.cover_uploaded,
                cover_dims: state.cover_dims,
                current: state.current,
                tracks_len: state.tracks.len(),
                scroll,
                visible_tracks,
                has_lyrics: state.lyrics.is_some(),
                lyrics_prev: prev.map(|line| line.text.clone()).filter(|t| !t.is_empty()),
                lyrics_current: cur.map(|line| line.text.clone()).filter(|t| !t.is_empty()),
                lyrics_next: next.map(|line| line.text.clone()).filter(|t| !t.is_empty()),
                current_words,
            }
        };

        let mut hits: Vec<HitBox> = Vec::new();
        draw.fill([px - 2.0, py - 2.0, pw + 4.0, ph + 4.0], 0xFF0A_0E17);
        draw.fill_gradient([px, py, pw, ph], 0xF016_1C2C, 0xF009_0C14);
        draw.fill([px, py, pw, header_h], 0xFF10_1622);
        draw.text("MUSIC PLAYER", [px + 12.0, py + 8.0], ACCENT, false);
        let right = format!("{}  {}", snap.status.label(), snap.repeat.label());
        let rw = draw.text_width(&right);
        draw.text(&right, [px + pw - rw - 10.0, py + 8.0], MUTED, false);

        if snap.cover && snap.cover_dims.0 > 0 && snap.cover_dims.1 > 0 {
            draw.sprite(
                COVER_ID,
                [0.0, 0.0, snap.cover_dims.0 as f32, snap.cover_dims.1 as f32],
                [cover_x, cover_y, art, art],
                None,
            );
        } else {
            draw.fill_gradient([cover_x, cover_y, art, art], 0xFF26_3854, 0xFF16_2033);
            let label = if snap.status == Status::Loading { "LOADING" } else { "NO COVER" };
            let tw = draw.text_width(label);
            draw.text(
                label,
                [cover_x + (art - tw) / 2.0, cover_y + art / 2.0 - 4.0],
                MUTED,
                false,
            );
        }
        let title = truncate(draw, &snap.title, maxw);
        draw.text(&title, [tx, top + 2.0], INK, false);
        let artist = if snap.artist.is_empty() { "Unknown artist".to_owned() } else { snap.artist.clone() };
        let artist = truncate(draw, &artist, maxw);
        draw.text(&artist, [tx, top + 14.0], 0xFFC9_D6EA, false);
        let album = truncate(draw, &snap.album, maxw);
        draw.text(&album, [tx, top + 25.0], MUTED, false);
        let status_line = format!(
            "{}  {} / {}",
            snap.status.label(),
            fmt_time(snap.pos),
            fmt_time(snap.duration)
        );
        draw.text(&status_line, [tx, top + 37.0], ACCENT_SOFT, false);
        if show_lyrics {
            if snap.has_lyrics {
                let lyric_base = top + if compact { 51.0 } else { 56.0 };
                if let Some(prev) = &snap.lyrics_prev {
                    let text = truncate(draw, prev, maxw);
                    draw.text(&text, [tx, lyric_base], DIM, false);
                }
                if let Some(current) = &snap.lyrics_current {
                    let current_y = lyric_base + if compact { 0.0 } else { 12.0 };
                    if !snap.current_words.is_empty() {
                        let mut x = tx;
                        let limit = tx + maxw;
                        for word in &snap.current_words {
                            if x >= limit {
                                break;
                            }
                            let text = truncate(draw, &word.text, limit - x);
                            if text.is_empty() {
                                break;
                            }
                            let color = if word.time_ms <= snap.pos { ACCENT } else { MUTED };
                            draw.text(&text, [x, current_y], color, false);
                            x += draw.text_width(&text);
                        }
                    } else {
                        let text = truncate(draw, current, maxw);
                        draw.text(&text, [tx, current_y], ACCENT, false);
                    }
                }
                if let Some(next) = &snap.lyrics_next {
                    let text = truncate(draw, next, maxw);
                    let next_y = lyric_base + if compact { 12.0 } else { 24.0 };
                    draw.text(&text, [tx, next_y], MUTED, false);
                }
            } else {
                let lyric_y = top + if compact { 55.0 } else { 68.0 };
                draw.text("No lyrics (.lrc)", [tx, lyric_y], DIM, false);
            }
        }

        let seek = [px + 12.0, seek_y, pw - 24.0, 6.0];
        let frac = if snap.duration > 0 {
            (snap.pos as f32 / snap.duration as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        draw.fill(seek, 0x33FF_FFFF);
        draw.fill([seek[0], seek[1], seek[2] * frac, seek[3]], ACCENT);
        draw.text(&fmt_time(snap.pos), [seek[0], time_y], MUTED, false);
        let total = fmt_time(snap.duration);
        let tw = draw.text_width(&total);
        draw.text(&total, [seek[0] + seek[2] - tw, time_y], MUTED, false);
        hits.push(HitBox { rect: seek, hit: Hit::Seek });

        let mut cx = px + 12.0;
        let play_label = if snap.status == Status::Playing { "||" } else { ">" };
        let buttons = [
            (Button::Prev, "|<"),
            (Button::PlayPause, play_label),
            (Button::Next, ">|"),
            (Button::Stop, "[]"),
            (Button::Shuffle, "SHUF"),
            (Button::Repeat, snap.repeat.label()),
        ];
        for (button, label) in buttons {
            let bw = draw.text_width(label) + 10.0;
            let rect = [cx, cy, bw, bh];
            let hovered = contains(rect, mouse);
            let active = match button {
                Button::Shuffle => snap.shuffle,
                Button::Repeat => snap.repeat != RepeatMode::Off,
                Button::PlayPause => snap.status == Status::Playing,
                _ => false,
            };
            let fill = if active {
                0x445C_C8FF
            } else if hovered {
                0x33FF_FFFF
            } else {
                0x22FF_FFFF
            };
            draw.fill(rect, fill);
            draw.text(
                label,
                [cx + 5.0, cy + (bh - 8.0) / 2.0],
                if active { ACCENT } else { INK },
                false,
            );
            hits.push(HitBox { rect, hit: Hit::Button(button) });
            cx += bw + 4.0;
        }
        let vw = 54.0;
        let vx = px + pw - 12.0 - vw;
        draw.text("V", [vx - 12.0, cy + (bh - 8.0) / 2.0], MUTED, false);
        let volume_rect = [vx, cy + (bh - 6.0) / 2.0, vw, 6.0];
        draw.fill(volume_rect, 0x33FF_FFFF);
        draw.fill(
            [vx, volume_rect[1], vw * snap.volume.clamp(0.0, 1.0), 6.0],
            ACCENT,
        );
        hits.push(HitBox { rect: [vx - 14.0, cy, vw + 14.0, bh], hit: Hit::Volume });

        draw.text(&format!("PLAYLIST ({})", snap.tracks_len), [pl_rect[0], pl_top], MUTED, false);
        if snap.tracks_len == 0 {
            draw.text(
                "Library is empty. Put audio files in muonium-music and run /music scan",
                [pl_rect[0], row_start + 4.0],
                DIM,
                false,
            );
        } else if visible_rows > 0 {
            if draw.push_clip(pl_rect).is_ok() {
                for (row, (index, line)) in snap.visible_tracks.iter().enumerate() {
                    let y = row_start + row as f32 * row_h;
                    let rect = [pl_rect[0], y, pl_rect[2], row_h - 1.0];
                    let hovered = contains(rect, mouse);
                    let selected = snap.current == Some(*index);
                    if selected {
                        draw.fill(rect, 0x445C_C8FF);
                    } else if hovered {
                        draw.fill(rect, 0x22FF_FFFF);
                    }
                    let text = truncate(draw, &format!("{}. {line}", index + 1), rect[2] - 8.0);
                    draw.text(
                        &text,
                        [rect[0] + 4.0, y + 2.0],
                        if selected { ACCENT_SOFT } else { 0xFFD8_E0EE },
                        false,
                    );
                    hits.push(HitBox { rect, hit: Hit::Track(*index) });
                }
                let _ = draw.pop_clip();
            }
        }

        {
            let mut state = self.state();
            state.playlist_scroll = snap.scroll;
            state.layout = Some(ScreenLayout {
                panel: [px, py, pw, ph],
                hits,
                seek,
                volume: volume_rect,
                playlist: pl_rect,
            });
        }
    }
}

#[mod_api::horizon_mod]
impl Hooks for Mod {
    fn register(&self, registrar: &mut dyn Registrar, _: &RegistrationContext) {
        for setting in settings() {
            let _ = registrar.register_setting(setting);
        }
        for (id, key, label) in [
            ("open", "key.keyboard.m", "muonium_horizon.key.open"),
            ("toggle", "key.keyboard.k", "muonium_horizon.key.toggle"),
            ("next", "key.keyboard.right.bracket", "muonium_horizon.key.next"),
            ("prev", "key.keyboard.left.bracket", "muonium_horizon.key.prev"),
            ("hud", "key.keyboard.j", "muonium_horizon.key.hud"),
        ] {
            registrar.register_key_mapping(
                KeyRegistration::new(id, key)
                    .label(label)
                    .category("muonium_horizon.key.category")
                    .context(KeyConflictContext::InGame),
            );
        }
    }

    fn register_client_commands(
        &self,
        _: &mut dyn ClientHost,
        event: &mut RegisterClientCommandsEvent<'_>,
    ) {
        event.commands.push(Command::new("music <subcommand:text>"));
    }

    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        if self.handle_command(host, event.command) {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn client_tick_post(&self, host: &mut dyn ClientHost, _: &mut ClientTickPostEvent) {
        self.tick(host);
    }

    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        if !host.on(ID) || host.local_player().is_none() {
            return;
        }
        if !host.setting_bool("hud").unwrap_or(true) {
            return;
        }
        let choice = host.setting_choice("hud_corner").unwrap_or(2) as usize;
        let corner = CORNERS[choice.min(CORNERS.len() - 1)].0;
        if !host.native_corner_shown(corner) {
            return;
        }
        let show_lyrics = host.setting_bool("show_lyrics").unwrap_or(true);
        let has_track = {
            let state = self.state();
            state.current.is_some()
        };
        if !has_track {
            return;
        }
        let draw = &mut *event.draw;
        self.render_hud(host, draw, corner, show_lyrics);
    }

    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return;
        }
        let show_lyrics = host.setting_bool("show_lyrics").unwrap_or(true);
        self.draw_player_screen(host, event, show_lyrics);
    }

    fn screen_mouse_button_pressed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseButtonPressedPreEvent<'_>,
    ) -> Flow {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return Flow::Continue;
        }
        if event.button != 0 {
            return Flow::Continue;
        }
        let mouse = event.screen.mouse;
        let (action, inside) = {
            let mut state = self.state();
            let Some(layout) = state.layout.clone() else {
                return Flow::Continue;
            };
            let inside = contains(layout.panel, mouse);
            let action = match hit_test(&layout, mouse) {
                Some(Hit::Button(button)) => {
                    state.dragging = None;
                    Some(Action::Button(button))
                }
                Some(Hit::Seek) => {
                    state.dragging = Some(Drag::Seek);
                    Some(Action::SeekFraction(fraction(layout.seek, mouse[0])))
                }
                Some(Hit::Volume) => {
                    state.dragging = Some(Drag::Volume);
                    Some(Action::SetVolume(fraction(layout.volume, mouse[0])))
                }
                Some(Hit::Track(index)) => {
                    state.dragging = None;
                    Some(Action::PlayIndex(index))
                }
                None => {
                    state.dragging = None;
                    None
                }
            };
            (action, inside)
        };
        if let Some(action) = action {
            self.queue(action);
        }
        if inside { Flow::Cancel } else { Flow::Continue }
    }

    fn screen_mouse_button_released_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseButtonReleasedPreEvent<'_>,
    ) -> Flow {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return Flow::Continue;
        }
        let was_dragging = {
            let mut state = self.state();
            let had = state.dragging.take().is_some();
            (had, state.layout.as_ref().is_some_and(|layout| contains(layout.panel, event.screen.mouse)))
        };
        if was_dragging.0 || was_dragging.1 {
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn screen_mouse_dragged_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseDraggedPreEvent<'_>,
    ) -> Flow {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return Flow::Continue;
        }
        let (drag, rect) = {
            let state = self.state();
            let Some(layout) = state.layout.as_ref() else {
                return Flow::Continue;
            };
            (
                state.dragging,
                Some(match state.dragging {
                    Some(Drag::Seek) => layout.seek,
                    Some(Drag::Volume) => layout.volume,
                    None => [0.0; 4],
                }),
            )
        };
        let Some(rect) = rect else {
            return Flow::Continue;
        };
        match drag {
            Some(Drag::Seek) => {
                self.queue(Action::SeekFraction(fraction(rect, event.screen.mouse[0])));
                Flow::Cancel
            }
            Some(Drag::Volume) => {
                self.queue(Action::SetVolume(fraction(rect, event.screen.mouse[0])));
                Flow::Cancel
            }
            None => Flow::Continue,
        }
    }

    fn screen_mouse_scrolled_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseScrolledPreEvent<'_>,
    ) -> Flow {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return Flow::Continue;
        }
        let mouse = event.screen.mouse;
        let mut state = self.state();
        let Some(layout) = state.layout.clone() else {
            return Flow::Continue;
        };
        if contains(layout.playlist, mouse) || contains(layout.panel, mouse) {
            let delta = event.scroll[1];
            if delta != 0.0 {
                let step = delta.abs().ceil().max(1.0) as usize;
                let total = state.tracks.len();
                if delta < 0.0 {
                    state.playlist_scroll = (state.playlist_scroll + step).min(total.saturating_sub(1));
                } else {
                    state.playlist_scroll = state.playlist_scroll.saturating_sub(step);
                }
            }
            Flow::Cancel
        } else {
            Flow::Continue
        }
    }

    fn screen_key_pressed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenKeyPressedPreEvent<'_>,
    ) -> Flow {
        if !host.on(ID) || host.mod_screen() != Some(ID) {
            return Flow::Continue;
        }
        match event.key {
            "key.keyboard.space" => {
                if !event.repeat {
                    self.queue(Action::Button(Button::PlayPause));
                }
                Flow::Cancel
            }
            "key.keyboard.left" => {
                self.queue(Action::SeekRelative(-5_000));
                Flow::Cancel
            }
            "key.keyboard.right" => {
                self.queue(Action::SeekRelative(5_000));
                Flow::Cancel
            }
            "key.keyboard.up" => {
                self.queue(Action::Button(Button::Prev));
                Flow::Cancel
            }
            "key.keyboard.down" => {
                self.queue(Action::Button(Button::Next));
                Flow::Cancel
            }
            "key.keyboard.s" => {
                let mut state = self.state();
                state.shuffle = !state.shuffle;
                Flow::Cancel
            }
            "key.keyboard.r" => {
                let mut state = self.state();
                state.repeat = state.repeat.next();
                Flow::Cancel
            }
            "key.keyboard.l" => {
                self.queue(Action::ToggleSetting("show_lyrics"));
                Flow::Cancel
            }
            _ => Flow::Continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_and_key_mapping_is_accepted() {
        for setting in settings() {
            assert_eq!(setting.check(), Ok(()), "{}", setting.key);
        }
        for (id, key, label) in [
            ("open", "key.keyboard.m", "muonium_horizon.key.open"),
            ("toggle", "key.keyboard.k", "muonium_horizon.key.toggle"),
            ("next", "key.keyboard.right.bracket", "muonium_horizon.key.next"),
            ("prev", "key.keyboard.left.bracket", "muonium_horizon.key.prev"),
            ("hud", "key.keyboard.j", "muonium_horizon.key.hud"),
        ] {
            let registration = KeyRegistration::new(id, key).label(label);
            assert_eq!(registration.id, id);
            assert_eq!(registration.key, key);
        }
        assert_eq!(CORNERS.len(), 4);
    }

    #[test]
    fn positions_and_playlist_scrolling_are_bounded() {
        let mut state = State::default();
        state.duration_ms = 10_000;
        state.status = Status::Playing;
        state.base_ms = 5_000;
        state.started_at = Some(1_000);
        assert_eq!(position_ms(&state, 2_000), 6_000);
        assert_eq!(position_ms(&state, 100_000), 10_000);
        state.status = Status::Paused;
        assert_eq!(position_ms(&state, 100_000), 5_000);
        assert_eq!(random_index(8, 12345) < 8, true);
        assert_eq!(random_index(0, 1), 0);
        assert_eq!(fraction([10.0, 0.0, 100.0, 4.0], 60.0), 0.5);
        assert_eq!(fraction([10.0, 0.0, 100.0, 4.0], -50.0), 0.0);
        assert_eq!(truncate(&DummyDraw, "hello", 100.0), "hello");
        assert_eq!(truncate(&DummyDraw, "hello world", 30.0), "hel...");
    }

    struct DummyDraw;
    impl DrawContext for DummyDraw {
        fn size(&self) -> [f32; 2] { [640.0, 360.0] }
        fn text_width(&self, text: &str) -> f32 { text.chars().count() as f32 * 5.0 }
    }
}
