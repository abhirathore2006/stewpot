//! What a recording is: found out from its content, never from a name, and never further than its bytes go.

use stewpot_protocol::dictation::{MAX_BYTES, MAX_SECONDS};

/// Shorter is a key pressed by accident, and a model makes up words for it.
pub const MIN_SECONDS: f64 = 0.3;

/// The formats that are taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// WAV with plain samples.
    Wav,
    /// FLAC.
    Flac,
    /// Ogg with Opus or Vorbis.
    Ogg,
    /// MP3.
    Mp3,
}

impl Kind {
    /// The ending of a file of this kind. Programs and servers go by it.
    pub fn extension(self) -> &'static str {
        match self {
            Kind::Wav => "wav",
            Kind::Flac => "flac",
            Kind::Ogg => "ogg",
            Kind::Mp3 => "mp3",
        }
    }

    /// Its media type.
    pub fn media_type(self) -> &'static str {
        match self {
            Kind::Wav => "audio/wav",
            Kind::Flac => "audio/flac",
            Kind::Ogg => "audio/ogg",
            Kind::Mp3 => "audio/mpeg",
        }
    }
}

/// A recording that was looked at.
#[derive(Clone, PartialEq)]
pub struct Sound {
    /// What it is.
    pub kind: Kind,
    /// How long it is.
    pub seconds: f64,
    /// Its content. Of WAV only the samples, under a header that is right.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for Sound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sound({:?}, {:.1} s)", self.kind, self.seconds)
    }
}

impl Sound {
    /// Look at a recording. The error is for the user.
    pub fn of(bytes: Vec<u8>) -> Result<Sound, String> {
        if bytes.is_empty() {
            return Err("the recording is empty".into());
        }
        if bytes.len() > MAX_BYTES {
            return Err(format!("the recording is larger than {} MB", MAX_BYTES >> 20));
        }
        let damaged = |kind: &str| format!("the recording looks like {kind} and cannot be read");
        let s = if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
            plain(&bytes)?
        } else if bytes.starts_with(b"fLaC") {
            Sound { kind: Kind::Flac, seconds: flac(&bytes).ok_or_else(|| damaged("FLAC"))?, bytes }
        } else if bytes.starts_with(b"OggS") {
            Sound { kind: Kind::Ogg, seconds: ogg(&bytes).ok_or_else(|| damaged("Ogg with something else than Opus or Vorbis"))?, bytes }
        } else if let Some(seconds) = mp3(&bytes) {
            Sound { kind: Kind::Mp3, seconds, bytes }
        } else {
            return Err("that is no recording that can be used; WAV, FLAC, Ogg and MP3 can".into());
        };
        if s.seconds > MAX_SECONDS as f64 + 1.0 {
            return Err(format!("the recording is longer than {} minutes", MAX_SECONDS / 60));
        }
        if s.seconds < MIN_SECONDS {
            return Err("the recording is too short to hold a word".into());
        }
        Ok(s)
    }

    /// The loudest sample, from 0 to 1, of WAV with 16 bits. `None` for all else.
    pub fn peak(&self) -> Option<f32> {
        let bits = (self.kind == Kind::Wav).then(|| u16::from_le_bytes([self.bytes[34], self.bytes[35]]))?;
        (bits == 16).then(|| loudest(&self.bytes[HEADER..]))
    }
}

/// The loudest of samples with 16 bits, from 0 to 1.
pub fn loudest(samples: &[u8]) -> f32 {
    samples.as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s).unsigned_abs()).max().unwrap_or_default() as f32 / 32768.0
}

/// Bytes before the samples in what [`wav`] makes.
const HEADER: usize = 44;

/// Samples as a WAV file.
fn write(format: u16, channels: u16, rate: u32, bits: u16, samples: &[u8]) -> Vec<u8> {
    let block = channels * (bits / 8);
    let mut out = Vec::with_capacity(HEADER + samples.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt \x10\0\0\0");
    out.extend_from_slice(&format.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    out.extend_from_slice(samples);
    out
}

/// One channel of 16-bit samples as a WAV file.
pub fn wav(rate: u32, samples: &[u8]) -> Vec<u8> {
    write(1, 1, rate, 16, samples)
}

/// Read WAV and write it anew. A program that was stopped, or wrote into a pipe, left lengths that are
/// wrong, and other parts of the file can say where and by whom it was made.
fn plain(b: &[u8]) -> Result<Sound, String> {
    let no = || "the recording looks like WAV and cannot be read".to_string();
    let u16_at = |i: usize| b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or_else(no);
    let u32_at = |i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(no);
    let (mut at, mut fmt) = (12, None);
    loop {
        let (name, len) = (b.get(at..at + 4).ok_or_else(no)?, u32_at(at + 4)? as usize);
        let body = at + 8;
        if name == b"fmt " {
            let format = match u16_at(body)? {
                // The real one is at the start of a longer description.
                0xFFFE => u16_at(body + 24)?,
                f => f,
            };
            fmt = Some((format, u16_at(body + 2)?, u32_at(body + 4)?, u16_at(body + 14)?));
        } else if name == b"data" {
            let (format, channels, rate, bits) = fmt.ok_or_else(no)?;
            if !matches!((format, bits), (1, 8 | 16 | 24 | 32) | (3, 32)) || !(1..=8).contains(&channels) || !(8000..=192_000).contains(&rate) {
                return Err("the recording is a kind of WAV that is not read; plain samples are".into());
            }
            let block = usize::from(channels) * usize::from(bits / 8);
            let rest = &b[body..];
            let samples = &rest[..if len == 0 { rest.len() } else { len.min(rest.len()) } / block * block];
            let seconds = (samples.len() / block) as f64 / f64::from(rate);
            return Ok(Sound { kind: Kind::Wav, seconds, bytes: write(format, channels, rate, bits, samples) });
        }
        at = body.checked_add(len + len % 2).ok_or_else(no)?;
    }
}

/// Seconds of FLAC, as its first block says. One that does not say is refused.
fn flac(b: &[u8]) -> Option<f64> {
    let info = b.get(8..8 + 34).filter(|_| b[4] & 0x7f == 0)?;
    let rate = u32::from(info[10]) << 12 | u32::from(info[11]) << 4 | u32::from(info[12]) >> 4;
    let samples = u64::from(info[13] & 0x0f) << 32 | u64::from(u32::from_be_bytes([info[14], info[15], info[16], info[17]]));
    (rate > 0 && samples > 0).then(|| samples as f64 / f64::from(rate))
}

/// Seconds of Ogg: the position that the last page tells. Every page is walked over, so that nothing
/// behind the sound goes along.
fn ogg(b: &[u8]) -> Option<f64> {
    let (mut at, mut rate, mut last, mut serial) = (0, 0u32, 0u64, None);
    while at < b.len() {
        let head = b.get(at..at + 27).filter(|h| h.starts_with(b"OggS"))?;
        let sizes = b.get(at + 27..at + 27 + usize::from(head[26]))?;
        let (body, len) = (at + 27 + sizes.len(), sizes.iter().map(|s| usize::from(*s)).sum::<usize>());
        let page = b.get(body..body + len)?;
        // One stream of sound, and nothing beside it.
        if *serial.get_or_insert(&head[14..18]) != &head[14..18] {
            return None;
        }
        if at == 0 {
            rate = if page.starts_with(b"OpusHead") {
                48_000
            } else if page.starts_with(b"\x01vorbis") {
                u32::from_le_bytes(page.get(12..16)?.try_into().ok()?)
            } else {
                return None;
            };
        }
        let position = u64::from_le_bytes(head[6..14].try_into().ok()?);
        if position != u64::MAX {
            last = last.max(position);
        }
        at = body + len;
    }
    (rate > 0 && last > 0).then(|| last as f64 / f64::from(rate))
}

/// Seconds of MP3: its frames, one after another. Two in a row have to be there, as the sign of one also
/// turns up elsewhere.
fn mp3(b: &[u8]) -> Option<f64> {
    let mut at = 0;
    if b.starts_with(b"ID3") {
        let n = b.get(6..10)?;
        at = 10 + n.iter().fold(0usize, |a, x| a << 7 | usize::from(x & 0x7f));
    }
    let (mut frames, mut seconds) = (0, 0.0);
    while let Some((len, long)) = b.get(at..at + 4).and_then(frame) {
        (at, frames, seconds) = (at + len, frames + 1, seconds + long);
    }
    // Old tags at the end are no sound, and anything else of some size is not MP3.
    (frames >= 2 && b.len().saturating_sub(at) < 4096).then_some(seconds)
}

/// Bytes and seconds of a frame of MP3.
fn frame(h: &[u8]) -> Option<(usize, f64)> {
    const ONE: [usize; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const TWO: [usize; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    // The sign of a frame, and layer III.
    if h[0] != 0xff || h[1] & 0xe6 != 0xe2 {
        return None;
    }
    let version = h[1] >> 3 & 3;
    let rate = [44_100, 48_000, 32_000].get(usize::from(h[2] >> 2 & 3))? >> match version {
        3 => 0,
        2 => 1,
        0 => 2,
        _ => return None,
    };
    let kbit = if version == 3 { ONE } else { TWO }.get(usize::from(h[2] >> 4).checked_sub(1)?).copied()?;
    let samples = if version == 3 { 1152 } else { 576 };
    let len = samples / 8 * kbit * 1000 / rate + usize::from(h[2] >> 1 & 1);
    Some((len, samples as f64 / rate as f64))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `seconds` of a tone.
    pub(crate) fn tone(seconds: f64) -> Vec<u8> {
        (0..(16_000.0 * seconds) as usize).map(|i| ((i as f64 * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect()
    }

    fn refused(b: Vec<u8>) -> String {
        Sound::of(b).unwrap_err()
    }

    fn page(position: u64, serial: u8, body: &[u8]) -> Vec<u8> {
        let mut p = b"OggS\0\0".to_vec();
        p.extend_from_slice(&position.to_le_bytes());
        p.extend_from_slice(&[serial, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, body.len() as u8]);
        p.extend_from_slice(body);
        p
    }

    fn mp3_of(frames: usize) -> Vec<u8> {
        // MPEG 1, layer III, 128 kbit/s, 44.1 kHz.
        let mut f = vec![0xff, 0xfb, 0x90, 0x00];
        f.resize(417, 0);
        f.repeat(frames)
    }

    fn flac_of(seconds: u64) -> Vec<u8> {
        let mut b = b"fLaC\x80\0\0\x22".to_vec();
        let mut info = [0u8; 34];
        (info[10], info[11], info[12]) = (0x03, 0xe8, 0x00);
        info[14..18].copy_from_slice(&((16_000 * seconds) as u32).to_be_bytes());
        b.extend_from_slice(&info);
        b
    }

    #[test]
    fn the_content_says_what_a_recording_is() {
        let ogg = [page(0, 1, b"OpusHead\x01\x01"), page(48_000 * 2, 1, b"x")].concat();
        for (bytes, kind, seconds) in [(wav(16_000, &tone(2.0)), Kind::Wav, 2.0), (flac_of(3), Kind::Flac, 3.0), (ogg, Kind::Ogg, 2.0), (mp3_of(100), Kind::Mp3, 2.6)] {
            let s = Sound::of(bytes).unwrap();
            assert!(s.kind == kind && (s.seconds - seconds).abs() < 0.05, "{s:?}");
        }
        for other in [&b"\x1aE\xdf\xa3 webm, as some browsers write it"[..], b"GIF89a", b"#!/bin/sh\nsay hello", b"\xff\xfb\x90\x00 only one"] {
            assert!(refused(other.to_vec()).contains("no recording that can be used"));
        }
        assert!(refused(vec![]).contains("empty"));
    }

    #[test]
    fn long_large_and_tiny_recordings_are_refused() {
        assert!(refused(vec![0; MAX_BYTES + 1]).contains("larger than 10 MB"));
        assert!(refused(wav(8_000, &vec![1; 16_000 * 302])).contains("longer than 5 minutes"));
        assert!(refused(flac_of(302)).contains("longer than 5 minutes"));
        assert!(refused(mp3_of(12_000)).contains("longer than 5 minutes"));
        assert!(refused([page(0, 1, b"OpusHead"), page(48_000 * 400, 1, b"x")].concat()).contains("longer than 5 minutes"));
        assert!(refused(wav(16_000, &tone(0.1))).contains("too short"));
    }

    #[test]
    fn wrong_lengths_are_put_right_and_nothing_else_goes_along() {
        let whole = wav(16_000, &tone(1.0));
        for len in [0u32, 0xffff_ffff, 0x7fff_f000] {
            let mut b = whole.clone();
            b[40..44].copy_from_slice(&len.to_le_bytes());
            b[4..8].copy_from_slice(&len.to_le_bytes());
            assert_eq!(Sound::of(b).unwrap().bytes, whole, "{len:x}");
        }
        let mut b = whole.clone();
        b.extend_from_slice(b"LIST\x0e\0\0\0INFOby somebody");
        assert_eq!(Sound::of(b).unwrap().bytes, whole);
        // Compressed samples, and a description that ends too early.
        let mut b = whole.clone();
        b[20] = 7;
        assert!(refused(b).contains("plain samples"));
        for n in [12, 20, 30, 43] {
            assert!(Sound::of(whole[..n].to_vec()).is_err(), "{n}");
        }
    }

    #[test]
    fn loudness_is_known() {
        assert_eq!(Sound::of(wav(16_000, &vec![0; 32_000])).unwrap().peak(), Some(0.0));
        assert!(Sound::of(wav(16_000, &tone(1.0))).unwrap().peak().is_some_and(|p| (0.2..0.3).contains(&p)));
        assert_eq!(Sound::of(flac_of(1)).unwrap().peak(), None);
    }
}
