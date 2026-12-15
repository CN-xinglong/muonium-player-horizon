//! The local music library: audio files in a folder, their title and artist, and the
//! lyric and cover files that sit beside them.
use std::fs;
use std::path::{Path, PathBuf};

/// Audio extensions the decoder tries. A file whose codec is not supported fails to load
/// with a message in chat; it does not break the rest of the playlist.
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "wav"];
/// Cover image names tried beside an audio file, in this order, before generic names.
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png"];
const MAX_DEPTH: usize = 8;
const MAX_TRACKS: usize = 20_000;

/// One song in the library.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub path: PathBuf,
    /// Title from the file name ("Artist - Title", or the whole stem).
    pub title: String,
    /// Artist from the file name, or an empty string.
    pub artist: String,
    /// Parent folder name, used when nothing else names the album.
    pub album: String,
    pub lyrics_path: Option<PathBuf>,
    pub cover_path: Option<PathBuf>,
}

impl TrackInfo {
    /// Title and artist as one line for chat and lists.
    pub fn display_line(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} - {}", self.title, self.artist)
        }
    }

    /// Title as shown, with metadata from an LRC file overriding the file name.
    pub fn meta_with_lyrics(
        &self,
        lyrics: Option<&crate::lrc::Lyrics>,
    ) -> (String, String, String) {
        let mut title = self.title.clone();
        let mut artist = self.artist.clone();
        let mut album = self.album.clone();
        if let Some(lyrics) = lyrics {
            if let Some(t) = lyrics.title.as_deref().filter(|t| !t.is_empty()) {
                title = t.to_owned();
            }
            if let Some(a) = lyrics.artist.as_deref().filter(|a| !a.is_empty()) {
                artist = a.to_owned();
            }
            if let Some(a) = lyrics.album.as_deref().filter(|a| !a.is_empty()) {
                album = a.to_owned();
            }
        }
        (title, artist, album)
    }
}

/// Scans `dir` recursively for audio files, sorted by path. Creates the folder when missing.
pub fn scan_library(dir: &Path) -> Vec<TrackInfo> {
    let _ = fs::create_dir_all(dir);
    let mut files = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = stack.pop() {
        if depth > MAX_DEPTH || files.len() >= MAX_TRACKS {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for path in children {
            if path.is_dir() {
                stack.push((path, depth + 1));
            } else if is_audio(&path) {
                files.push(path);
                if files.len() >= MAX_TRACKS {
                    break;
                }
            }
        }
    }
    files.sort();
    files.into_iter().map(track_from_path).collect()
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| AUDIO_EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(ext)))
}

fn track_from_path(path: PathBuf) -> TrackInfo {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown")
        .trim()
        .to_owned();
    // "Artist - Title": split at the first spaced hyphen.
    let (title, artist) = match stem.split_once(" - ") {
        Some((artist, title)) if !artist.trim().is_empty() && !title.trim().is_empty() => {
            (title.trim().to_owned(), artist.trim().to_owned())
        }
        _ => (stem, String::new()),
    };
    let album = path
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_owned();
    let lyrics_path = sidecar_lyrics(&path);
    let cover_path = sidecar_cover(&path);
    TrackInfo {
        path,
        title,
        artist,
        album,
        lyrics_path,
        cover_path,
    }
}

fn sidecar_lyrics(path: &Path) -> Option<PathBuf> {
    for ext in ["lrc", "LRC"] {
        let candidate = path.with_extension(ext);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn sidecar_cover(path: &Path) -> Option<PathBuf> {
    if let Some(stem) = path.file_stem() {
        for ext in COVER_EXTENSIONS {
            let candidate = path.with_file_name(format!(
                "{}.{}",
                stem.to_string_lossy(),
                ext
            ));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let folder = path.parent()?;
    for name in ["cover", "folder", "albumart", "front"] {
        for ext in COVER_EXTENSIONS {
            let candidate = folder.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_artist_and_title() {
        let track = track_from_path(PathBuf::from(r"D:\music\Example Artist - My Song.mp3"));
        assert_eq!(track.artist, "Example Artist");
        assert_eq!(track.title, "My Song");
        assert_eq!(track.album, "music");
    }

    #[test]
    fn keeps_a_stem_without_separator() {
        let track = track_from_path(PathBuf::from(r"D:\music\Untitled.flac"));
        assert_eq!(track.artist, "");
        assert_eq!(track.title, "Untitled");
    }

    #[test]
    fn recognizes_audio_extensions_case_insensitively() {
        assert!(is_audio(Path::new("a.MP3")));
        assert!(is_audio(Path::new("a.WaV")));
        assert!(is_audio(Path::new("a.flac")));
        assert!(is_audio(Path::new("a.ogg")));
        assert!(!is_audio(Path::new("a.txt")));
        assert!(!is_audio(Path::new("a.lrc")));
    }
}
