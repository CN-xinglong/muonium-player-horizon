//! Decoding a track to 16-bit PCM, preparing cover art, and loading the lyrics beside it.
use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::library::TrackInfo;

/// The largest `start + samples` a `play_local_pcm` call takes.
const MAX_SAMPLES: usize = 28_800_000;
const MIN_RATE: u32 = 8_000;
const MAX_RATE: u32 = 192_000;
/// Cover art is stored at most this many pixels per side.
const COVER_SIDE: u32 = 128;

/// Decoded PCM, interleaved signed 16-bit, plus its rate and channel count.
#[derive(Clone, Debug)]
pub struct AudioData {
    pub samples: Vec<i16>,
    pub rate: u32,
    pub channels: u16,
    /// The source track's length in milliseconds.
    pub duration_ms: u64,
}

impl AudioData {
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }
}

/// RGBA pixels of a square cover image, row by row from the top left.
#[derive(Clone, Debug)]
pub struct CoverImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Everything a worker decodes for one track, off the game thread.
pub struct LoadedTrack {
    pub audio: AudioData,
    pub lyrics: Option<crate::lrc::Lyrics>,
    pub cover: Option<CoverImage>,
}

/// Decodes `track` in full. Called on a worker thread.
pub fn load_track(track: &TrackInfo) -> Result<LoadedTrack, String> {
    let audio = decode_audio(&track.path)?;
    let lyrics = track
        .lyrics_path
        .as_deref()
        .and_then(crate::lrc::load_lrc);
    let cover = track
        .cover_path
        .as_deref()
        .and_then(|path| decode_cover(path).ok());
    Ok(LoadedTrack {
        audio,
        lyrics,
        cover,
    })
}

/// Decodes any format Symphonia recognizes in the file, downmixes to mono or stereo, and
/// resamples down when needed so the track fits in one `play_local_pcm` call.
pub fn decode_audio(path: &Path) -> Result<AudioData, String> {
    let file = File::open(path).map_err(|e| format!("open: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| format!("unsupported format: {e}"))?;
    let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(
            track
                .codec_params
                .as_ref()
                .and_then(|params| params.audio())
                .ok_or("no audio codec parameters")?,
            &AudioDecoderOptions::default(),
        )
        .map_err(|e| format!("unsupported codec: {e}"))?;

    let mut source_rate = 44_100u32;
    let mut source_channels = 0usize;
    let mut source_frames: u64 = 0;
    // Interleaved source samples after they are decoded, kept in the source channel layout.
    let mut decoded: Vec<f32> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(e) => return Err(format!("read error: {e}")),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buffer = match decoder.decode(&packet) {
            Ok(buffer) => buffer,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(_)) => continue,
            Err(e) => return Err(format!("decode error: {e}")),
        };
        let spec = buffer.spec();
        let buffer_channels = spec.channels().count().max(1);
        if source_channels == 0 {
            source_channels = buffer_channels;
        }
        source_rate = spec.rate();
        let mut samples = vec![0.0f32; buffer.samples_interleaved()];
        buffer.copy_to_slice_interleaved(&mut samples);
        source_frames += (samples.len() / buffer_channels) as u64;
        decoded.extend_from_slice(&samples);
    }

    if source_channels == 0 || source_frames == 0 || decoded.is_empty() {
        return Err("no audio samples".into());
    }
    if source_rate == 0 {
        return Err("audio rate is zero".into());
    }

    // Downmix: mono stays mono, everything else becomes stereo with the first two channels.
    let output_channels: usize = if source_channels == 1 { 1 } else { 2 };
    let output_frames = source_frames as usize;
    let mut pcm: Vec<f32> = Vec::with_capacity(output_frames * output_channels);
    match (source_channels, output_channels) {
        (1, 1) => pcm.extend_from_slice(&decoded),
        (_, 2) => {
            for frame in decoded.chunks_exact(source_channels) {
                let left = frame[0];
                let right = frame.get(1).copied().unwrap_or(left);
                pcm.push(left);
                pcm.push(right);
            }
        }
        _ => return Err("unsupported channel layout".into()),
    }
    drop(decoded);

    let duration_ms = (output_frames as u128 * 1000 / source_rate as u128) as u64;
    let duration_seconds = output_frames as f64 / source_rate as f64;
    // Pick the highest rate that still fits inside one play_local_pcm call.
    let mut target_rate = source_rate.min(48_000);
    if target_rate < MIN_RATE {
        target_rate = MIN_RATE;
    }
    if (output_frames as f64 * target_rate as f64 / source_rate as f64)
        * output_channels as f64
        > MAX_SAMPLES as f64
    {
        let max_rate = (MAX_SAMPLES as f64 / (output_channels as f64 * duration_seconds)).floor();
        if max_rate < MIN_RATE as f64 {
            return Err(format!(
                "track is too long ({:.0} min); the maximum is about 30 minutes of stereo audio",
                duration_seconds / 60.0
            ));
        }
        target_rate = (max_rate as u32).min(target_rate);
    }
    target_rate = target_rate.clamp(MIN_RATE, MAX_RATE);

    let out_frames = (output_frames as f64 * target_rate as f64 / source_rate as f64).round() as usize;
    let mut samples: Vec<i16> = Vec::with_capacity(out_frames * output_channels);
    let ratio = source_rate as f64 / target_rate as f64;
    for i in 0..out_frames {
        let src_pos = i as f64 * ratio;
        let base = src_pos.floor() as usize;
        let frac = (src_pos - base as f64) as f32;
        let base = base.min(output_frames - 1);
        let next = (base + 1).min(output_frames - 1);
        for channel in 0..output_channels {
            let a = pcm[base * output_channels + channel];
            let b = pcm[next * output_channels + channel];
            let value = a + (b - a) * frac;
            samples.push((value.clamp(-1.0, 1.0) * 32_767.0) as i16);
        }
    }

    Ok(AudioData {
        samples,
        rate: target_rate,
        channels: output_channels as u16,
        duration_ms,
    })
}

/// Reads a JPEG or PNG cover image, centre-crops it to a square and scales it to 128 px.
pub fn decode_cover(path: &Path) -> Result<CoverImage, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cover: {e}"))?;
    let image = image::load_from_memory(&bytes).map_err(|e| format!("cover: {e}"))?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let side = width.min(height).max(1);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    let cropped = image::imageops::crop_imm(&rgba, x, y, side, side).to_image();
    let resized = image::imageops::resize(
        &cropped,
        COVER_SIDE,
        COVER_SIDE,
        image::imageops::FilterType::Triangle,
    );
    Ok(CoverImage {
        width: COVER_SIDE,
        height: COVER_SIDE,
        rgba: resized.into_raw(),
    })
}
