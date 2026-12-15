# Muonium Player for Horizon

A local, in-game music player for Horizon, with features similar to the
[MuoniumPlayer](https://github.com/zihe114514/MuoniumPlayer-multiversion) Minecraft mod:

- Plays **MP3, FLAC, OGG/Vorbis and WAV** files from a music folder, decoded on a worker
  thread so the game thread is never blocked by a large file.
- **HUD mini player** in any corner: cover art thumbnail, title, artist, state, progress
  bar and time, plus the current lyric line above the hotbar.
- **Full player screen** (`M` / `/music open`) with cover art, title/artist/album, a
  clickable progress bar, previous/play-pause/next/stop, shuffle, repeat (off/all/one),
  a volume slider and a scrollable, clickable playlist, with lyrics shown beside the
  cover.
- **LRC lyrics**: line timestamps, multiple timestamps per line, `[ti:]` / `[ar:]` /
  `[al:]` / `[offset:]`, enhanced `<mm:ss.xx>` word timestamps (parsed and timed), and
  UTF-8/UTF-16 files. Put `Song.lrc` beside `Song.mp3`.
- **Cover art**: `Song.jpg` / `Song.png` beside the audio file, else `cover.*`,
  `folder.*`, `albumart.*` or `front.*` in the same folder; center-cropped and uploaded
  as a dynamic texture.
- **Key mappings** (Options > Controls): open (`M`), play/pause (`K`), next (`]`),
  previous (`[`), toggle HUD (`J`).
- **Commands**: `/music open|play [number|text]|pause|resume|toggle|stop|next|prev`,
  `/music list [page]|scan [folder]|seek <seconds>|volume <0-100>`,
  `/music shuffle [on|off]|repeat [off|all|one]|hud|lyrics|status`.
- **Settings** on the mod's Config page: HUD on/off, HUD corner, volume, lyrics on/off,
  and pausing vanilla music while the player is active.
- Pausing and seeking resume at the exact frame offset through `play_local_pcm`'s
  `start` frame, and tracks longer than one 28.8-million-sample PCM call are resampled
  down so they still fit (up to about 30 minutes of stereo).

## Music folder

Put audio files in `<Horizon instance folder>/muonium-music`. Subfolders are scanned
recursively; file names of the form `Artist - Title.ext` fill in artist and title.
Run `/music scan` after adding files, or `/music scan <folder>` to point the player at
another folder (remembered in `horizon-mod-data/muonium_horizon/music_dir.txt`).

## Build

The mod is a native `.hmod` pinned to Horizon build
`7ec3f5b46c2cd06bff377e8080bffef3e7edff19` (game 26.3). It uses only the public
`horizon-mod-api` crate, plus the pure-Rust `symphonia` and `image` crates.

With the Horizon launcher and a prepared 26.3 instance:

```sh
horizon-launcher native-lock path/to/muonium_horizon
horizon-launcher native-build path/to/muonium_horizon --instance INSTANCE --trust-native-code
```

The launcher compiles the mod against that build's SDK and makes it available to the
instance. Or, with `cargo horizon-mod` (Rust 1.99.1 and the pinned toolchain):

```sh
cargo horizon-mod build
cargo horizon-mod run
```

## Limitations

This is a local-file player, not a streaming client: online sources (NetEase Cloud
Music, QQ Music, YouTube Music, etc.), LX scripts, audio effects (ViPER/JamesDSP),
automix, listen-together rooms and 3D world lyrics from MuoniumPlayer are not
implemented. Audio is decoded whole before playback (worker thread), so a very large
file takes a moment to load; a track longer than about 30 minutes at the lowest
supported rate is refused with a chat message. Single-player pause-menu time is
accounted for in the displayed position, but the underlying sound keeps Horizon's
normal pause behavior. `.m4a`/AAC files are not listed; only the four formats above
are supported.

The implementation is original Rust code written against the public Horizon mod API;
MuoniumPlayer is Apache-2.0 licensed and was used only as a feature reference.

## Screenshots

![HUD in a world](docs/screenshots/hud.png)
![Player screen](docs/screenshots/player.png)

## Verified

Verified on Windows x64 against Horizon `nightly-2026-12-13-7ec3f5b`
(build `7ec3f5b46c2cd06bff377e8080bffef3e7edff19`, Minecraft 26.3), built with
`horizon-launcher native-build` (Rust 1.99.1, MinGW-w64) and loaded into a real
off-screen world through `horizon-ctl`:

- `cargo test --lib`: **9 passed** (LRC parsing, file-name splitting, settings and key
  specs, bounded position/seek logic).
- In game: WAV, MP3, FLAC and OGG files all decoded and played (the engine's own sound
  list showed `muonium_horizon:track` playing); HUD cover art, title/artist, progress,
  time and the timed lyric line rendered; the full player screen showed cover, album,
  line and enhanced word lyrics, seek bar, volume slider and the scrollable playlist.
- Input: mouse pause/play (position stayed frozen while paused and resumed advancing),
  seek by clicking the progress bar, volume slider (setting persisted to
  `horizon-mods/.horizon-mod-data/muonium_horizon/volume`), playlist row click, space
  and arrow keys on the player screen, Escape close, key mappings M / K / J, and the
  `/music` commands (open, play by number or text, pause, resume, toggle, stop, next,
  prev, list, scan, seek, volume, shuffle, repeat, hud, lyrics, status).
- Automatic end of track, repeat all (wraps to the first track), repeat one (restarts
  the same track), repeat off (stops after the last track), shuffle next, and the
  single-player pause menu freezing the displayed position.

Not covered by this run: other operating systems/architectures, other Horizon builds,
multiplayer and dedicated-server use (the mod is client-side), a real audio-device
listening test (the engine reported the track as a live sound channel; no audio capture
command was available in this build), and the Config page opened through the in-game
Options > Mods UI (settings were changed through the mod's own commands and key
mapping and read back from disk).

`Cargo.toml` pins `autocfg = "=1.5.1"` because Horizon's own locked `num-traits`
depends on that version and the launcher refuses a mod lock that changes a shared
game pin. Regenerate the lock with `horizon-launcher native-lock . --update-lock`
after changing dependencies; the exact pin keeps the shared package graph compatible.

Sample files for a quick test live in `examples/music`: WAV, MP3, FLAC and OGG
versions of a short melody, an enhanced LRC file and a PNG cover. Copy them into the
instance's `muonium-music` folder and run `/music scan`.
