//! LRC lyrics: line timestamps, optional enhanced per-word timestamps,
//! metadata tags, and the current line at a playback position.
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub offset_ms: i64,
    pub lines: Vec<LyricLine>,
}

#[derive(Clone, Debug)]
pub struct LyricLine {
    /// Display time in milliseconds, already adjusted by `offset_ms`.
    pub time_ms: u64,
    pub text: String,
    /// Enhanced LRC `<mm:ss.xx>` word timings, empty for plain LRC.
    pub words: Vec<LyricWord>,
}

#[derive(Clone, Debug)]
pub struct LyricWord {
    pub time_ms: u64,
    pub text: String,
}

pub fn load_lrc(path: &Path) -> Option<Lyrics> {
    let bytes = fs::read(path).ok()?;
    Some(parse_lrc(&decode_text(&bytes)))
}

fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Parses "mm:ss", "mm:ss.xx", "mm:ss.xxx" or "mm:ss:xx" into milliseconds.
fn parse_time(text: &str) -> Option<u64> {
    let text = text.trim();
    let (minutes, rest) = text.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    // Seconds may carry a fraction after '.' or ':'.
    let (seconds, fraction) = if let Some((s, f)) = rest.split_once('.') {
        (s, Some(f))
    } else if let Some((s, f)) = rest.split_once(':') {
        (s, Some(f))
    } else {
        (rest, None)
    };
    let seconds: u64 = seconds.trim().parse().ok()?;
    let fraction_ms = match fraction {
        None => 0,
        Some(f) => {
            let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                0
            } else {
                let value: u64 = digits.parse().ok()?;
                let scale = 10u64.pow(digits.len().min(3) as u32);
                value * 1000 / scale
            }
        }
    };
    Some(minutes * 60_000 + seconds * 1000 + fraction_ms)
}

/// Parses a tag body like "ti:Song" or "offset:-120". Timestamp tags return None.
fn parse_meta(tag: &str) -> Option<(String, String)> {
    let (key, value) = tag.split_once(':')?;
    let key = key.trim().to_ascii_lowercase();
    if key.is_empty() || key.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Only metadata tags with alphabetic keys are recognized.
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    Some((key, value.trim().to_owned()))
}

pub fn parse_lrc(text: &str) -> Lyrics {
    let mut lyrics = Lyrics::default();
    let mut raw: Vec<(u64, String, Vec<(u64, String)>)> = Vec::new();
    for raw_line in text.lines() {
        let mut rest = raw_line.trim();
        let mut times: Vec<u64> = Vec::new();
        loop {
            if !rest.starts_with('[') {
                break;
            }
            let Some(end) = rest.find(']') else {
                break;
            };
            let tag = &rest[1..end];
            if let Some(time) = parse_time(tag) {
                times.push(time);
            } else if let Some((key, value)) = parse_meta(tag) {
                match key.as_str() {
                    "ti" => lyrics.title = Some(value),
                    "ar" => lyrics.artist = Some(value),
                    "al" => lyrics.album = Some(value),
                    "offset" => {
                        if let Ok(offset) = value.parse::<i64>() {
                            lyrics.offset_ms = offset;
                        }
                    }
                    _ => {}
                }
            }
            rest = &rest[end + 1..];
        }
        if times.is_empty() {
            continue;
        }
        let lyric_text = rest.trim().to_owned();
        for time in times {
            let (clean_text, words) = parse_words(&lyric_text, time);
            raw.push((time, clean_text, words));
        }
    }
    let offset = lyrics.offset_ms;
    let adjust = |time: u64| -> u64 { (time as i64 - offset).max(0) as u64 };
    let mut lines: Vec<LyricLine> = raw
        .into_iter()
        .map(|(time_ms, text, words)| LyricLine {
            time_ms: adjust(time_ms),
            text,
            words: words
                .into_iter()
                .map(|(time, text)| LyricWord {
                    time_ms: adjust(time),
                    text,
                })
                .collect(),
        })
        .collect();
    lines.sort_by_key(|line| line.time_ms);
    lyrics.lines = lines;
    lyrics
}

/// Enhanced LRC: "hello <mm:ss.xx>world". Returns the display text with the timing
/// tags removed, and the timed words (empty when the line has no timing tags).
fn parse_words(text: &str, line_time: u64) -> (String, Vec<(u64, String)>) {
    let mut words = Vec::new();
    let mut clean = String::new();
    let mut leading = String::new();
    let mut rest = text;
    let mut pending_time: Option<u64> = None;
    let mut saw_time = false;
    while !rest.is_empty() {
        if let Some(after_open) = rest.strip_prefix('<')
            && let Some(end) = after_open.find('>')
            && let Some(time) = parse_time(&after_open[..end])
        {
            if !saw_time && !leading.is_empty() {
                words.push((line_time, std::mem::take(&mut leading)));
            }
            pending_time = Some(time);
            saw_time = true;
            rest = &after_open[end + 1..];
            continue;
        }
        if rest.starts_with('<') {
            // A '<' that does not start a timing tag is ordinary text.
            let ch = rest.chars().next().unwrap();
            let segment = &rest[..ch.len_utf8()];
            clean.push_str(segment);
            if saw_time {
                let time = pending_time.take().unwrap_or(line_time);
                words.push((time, segment.to_owned()));
            } else {
                leading.push_str(segment);
            }
            rest = &rest[ch.len_utf8()..];
            continue;
        }
        let next = rest.find('<').unwrap_or(rest.len());
        let segment = &rest[..next];
        clean.push_str(segment);
        if saw_time {
            let time = pending_time.take().unwrap_or(line_time);
            words.push((time, segment.to_owned()));
        } else {
            leading.push_str(segment);
        }
        rest = &rest[next..];
    }
    if saw_time {
        (clean, words)
    } else {
        (text.to_owned(), Vec::new())
    }
}

/// The index of the line playing at `position_ms`, if any line has started.
pub fn current_line(lines: &[LyricLine], position_ms: u64) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let index = lines.partition_point(|line| line.time_ms <= position_ms);
    index.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_timestamps_and_metadata() {
        let lyrics = parse_lrc(
            "[ti:Test Song]\n[ar:Someone]\n[al:Record]\n[00:01.50]First line\n[01:02.345][02:00]Second line\n",
        );
        assert_eq!(lyrics.title.as_deref(), Some("Test Song"));
        assert_eq!(lyrics.artist.as_deref(), Some("Someone"));
        assert_eq!(lyrics.album.as_deref(), Some("Record"));
        assert_eq!(lyrics.lines.len(), 3);
        assert_eq!(lyrics.lines[0].time_ms, 1_500);
        assert_eq!(lyrics.lines[1].time_ms, 62_345);
        assert_eq!(lyrics.lines[1].text, "Second line");
        assert_eq!(lyrics.lines[2].time_ms, 120_000);
    }

    #[test]
    fn parses_enhanced_words() {
        let lyrics = parse_lrc("[00:01.00]<00:01.00>Hello <00:01.50>world\n");
        let line = &lyrics.lines[0];
        assert_eq!(line.text, "Hello world");
        assert_eq!(line.words.len(), 2);
        assert_eq!(line.words[0].time_ms, 1_000);
        assert_eq!(line.words[0].text, "Hello ");
        assert_eq!(line.words[1].time_ms, 1_500);
        assert_eq!(line.words[1].text, "world");
    }

    #[test]
    fn applies_offset() {
        let lyrics = parse_lrc("[offset:500]\n[00:01.00]Later\n");
        assert_eq!(lyrics.lines[0].time_ms, 500);
    }

    #[test]
    fn finds_the_line_at_a_position() {
        let lyrics = parse_lrc("[00:00.00]A\n[00:02.00]B\n[00:04.00]C\n");
        assert_eq!(current_line(&lyrics.lines, 0), Some(0));
        assert_eq!(current_line(&lyrics.lines, 1_999), Some(0));
        assert_eq!(current_line(&lyrics.lines, 2_000), Some(1));
        assert_eq!(current_line(&lyrics.lines, 9_000), Some(2));
        assert_eq!(current_line(&lyrics.lines, 0), Some(0));
        assert_eq!(current_line(&[], 0), None);
    }
}
