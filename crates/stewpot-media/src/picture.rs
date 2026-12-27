//! Pictures: how large they are, and without what is hidden in them.
//!
//! Only the parts that are needed to draw a picture are copied. Everything else stays behind, known
//! or not: places and times, cameras, comments, colour profiles that name a screen, small copies of
//! the picture from before it was cropped, and whatever follows its end.

use crate::Kind;

/// A picture without hidden data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Its type.
    pub kind: Kind,
    /// Its content.
    pub bytes: Vec<u8>,
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
}

/// Measure a picture and leave out what is hidden in it. The error is for the user.
pub fn picture(b: &[u8]) -> Result<Picture, String> {
    let kind = crate::kind(b).filter(|k| *k != Kind::Pdf).ok_or("it is not a picture")?;
    let read = match kind {
        Kind::Png => png(b),
        Kind::Jpeg => jpeg(b),
        Kind::Gif => gif(b),
        _ => webp(b),
    };
    let (bytes, width, height) = read.ok_or("the picture is damaged")?;
    if width == 0 || height == 0 {
        return Err("the picture is empty".into());
    }
    Ok(Picture { kind, bytes, width, height })
}

type Read = Option<(Vec<u8>, u32, u32)>;

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    let b = b.get(at..at + 3)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], 0]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn png(b: &[u8]) -> Read {
    let mut out = b[..8].to_vec();
    let (mut at, mut size, mut drawn) = (8usize, None, false);
    loop {
        let len = be32(b, at)? as usize;
        let name = b.get(at + 4..at + 8)?;
        let end = at.checked_add(12)?.checked_add(len)?;
        let whole = b.get(at..end)?;
        if size.is_none() {
            if name != b"IHDR" || len != 13 {
                return None;
            }
            size = Some((be32(b, at + 8)?, be32(b, at + 12)?));
        }
        match name {
            b"IHDR" | b"PLTE" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" => out.extend(whole),
            b"IDAT" => {
                drawn = true;
                out.extend(whole);
            }
            b"IEND" => {
                out.extend(whole);
                let (w, h) = size?;
                return drawn.then_some((out, w, h));
            }
            _ => {}
        }
        at = end;
    }
}

/// Which way is up, from the hidden data of a photo. It is the only part of that which changes the
/// picture.
fn orientation(app1: &[u8]) -> Option<u8> {
    let t = app1.strip_prefix(b"Exif\0\0")?;
    let little = t.starts_with(b"II");
    let two = |at| if little { le16(t, at) } else { be16(t, at) };
    let first = if little { le32(t, 4)? } else { be32(t, 4)? } as usize;
    let count = two(first)? as usize;
    (0..count).map(|i| first + 2 + i * 12).take_while(|at| at + 12 <= t.len()).find(|at| two(*at) == Some(0x112)).and_then(|at| two(at + 8)).filter(|v| (2..=8).contains(v)).map(|v| v as u8)
}

fn jpeg(b: &[u8]) -> Read {
    let mut out = vec![0xff, 0xd8];
    let (mut at, mut size, mut up, mut drawn) = (2usize, None, None, false);
    loop {
        if *b.get(at)? != 0xff {
            return None;
        }
        // Any number of 0xff may come before the marker.
        while *b.get(at + 1)? == 0xff {
            at += 1;
        }
        let marker = b[at + 1];
        if marker == 0xd9 {
            out.extend([0xff, 0xd9]);
            let (w, h) = size.filter(|_| drawn)?;
            if let Some(v) = up {
                // One entry: the orientation, and nothing else.
                let mut exif = vec![0xff, 0xe1, 0, 34];
                exif.extend(b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0");
                exif.extend([v, 0, 0, 0, 0, 0, 0]);
                out.splice(2..2, exif);
            }
            return Some((out, w, h));
        }
        let len = be16(b, at + 2)? as usize;
        if len < 2 {
            return None;
        }
        let end = at + 2 + len;
        let (whole, data) = (b.get(at..end)?, b.get(at + 4..end)?);
        match marker {
            // Tables, and the frame itself.
            0xc4 | 0xcc | 0xdb | 0xdc | 0xdd => out.extend(whole),
            0xc0..=0xcf => {
                size.get_or_insert((be16(data, 3)?, be16(data, 1)?));
                out.extend(whole);
            }
            // Without the small copy that can follow.
            0xe0 if data.starts_with(b"JFIF\0") && data.len() >= 14 => {
                out.extend([0xff, 0xe0, 0, 16]);
                out.extend(&data[..12]);
                out.extend([0, 0]);
            }
            // Says how the colours are kept.
            0xee if data.starts_with(b"Adobe") && data.len() >= 12 => {
                out.extend([0xff, 0xee, 0, 14]);
                out.extend(&data[..12]);
            }
            0xe1 => up = up.or_else(|| orientation(data)),
            0xda => {
                size?;
                drawn = true;
                out.extend(whole);
                let mut to = end;
                // The picture goes on to the next marker that is not part of it.
                while !(*b.get(to)? == 0xff && !matches!(*b.get(to + 1)?, 0 | 0xd0..=0xd7)) {
                    to += 1;
                }
                out.extend(&b[end..to]);
                at = to;
                continue;
            }
            _ => {}
        }
        at = end;
    }
}

/// The end of a row of blocks that each say how long they are.
fn blocks(b: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let n = *b.get(at)? as usize;
        at += 1 + n;
        if n == 0 {
            return Some(at);
        }
    }
}

fn gif(b: &[u8]) -> Read {
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    let size = (le16(b, 6)?, le16(b, 8)?);
    let mut at = 13 + table(*b.get(10)?);
    let mut out = b.get(..at)?.to_vec();
    let mut drawn = false;
    loop {
        let from = at;
        match *b.get(at)? {
            0x3b => {
                out.push(0x3b);
                return drawn.then_some((out, size.0, size.1));
            }
            0x2c => {
                at = blocks(b, at + 11 + table(*b.get(at + 9)?))?;
                drawn = true;
                out.extend(b.get(from..at)?);
            }
            0x21 => {
                let label = *b.get(at + 1)?;
                at = blocks(b, at + 2)?;
                let part = b.get(from..at)?;
                // How long a frame is shown, and how often all are.
                if label == 0xf9 || label == 0xff && part.len() == 19 && part[3..].starts_with(b"NETSCAPE2.0") {
                    out.extend(part);
                }
            }
            _ => return None,
        }
    }
}

/// The parts of a WebP file, or of a frame in it.
fn chunks(b: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let (mut at, mut out) = (0usize, vec![]);
    while at < b.len() {
        let len = le32(b, at + 4)? as usize;
        let end = (at + 8).checked_add(len)?;
        out.push((&b[at..at + 4], b.get(at + 8..end)?));
        at = end + len % 2;
    }
    Some(out)
}

fn put(out: &mut Vec<u8>, name: &[u8], data: &[u8]) {
    out.extend(name);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

fn webp(b: &[u8]) -> Read {
    let end = (le32(b, 4)? as usize).checked_add(8)?;
    let mut size = None;
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let mut drawn = false;
    for (name, data) in chunks(b.get(12..end)?)? {
        match name {
            b"VP8X" => {
                size.get_or_insert((le24(data, 4)? + 1, le24(data, 7)? + 1));
                let mut d = data.get(..10)?.to_vec();
                // There is no colour profile, EXIF or XMP any more.
                d[0] &= !0x2c;
                put(&mut out, name, &d);
            }
            b"VP8 " => {
                size.get_or_insert((le16(data, 6)? & 0x3fff, le16(data, 8)? & 0x3fff));
                drawn = true;
                put(&mut out, name, data);
            }
            b"VP8L" => {
                let bits = le32(data, 1)?;
                size.get_or_insert(((bits & 0x3fff) + 1, (bits >> 14 & 0x3fff) + 1));
                drawn = true;
                put(&mut out, name, data);
            }
            b"ALPH" | b"ANIM" => put(&mut out, name, data),
            b"ANMF" => {
                let mut d = data.get(..16)?.to_vec();
                for (n, x) in chunks(&data[16..])? {
                    if [&b"VP8 "[..], b"VP8L", b"ALPH"].contains(&n) {
                        put(&mut d, n, x);
                    }
                }
                drawn = true;
                put(&mut out, name, &d);
            }
            _ => {}
        }
    }
    let len = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&len.to_le_bytes());
    let (w, h) = size.filter(|_| drawn)?;
    Some((out, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"48.8583N 2.2945E";

    fn chunk(name: &[u8], data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32).to_be_bytes()[..], name, data, &[0; 4]].concat()
    }

    fn part(marker: u8, data: &[u8]) -> Vec<u8> {
        [&[0xff, marker][..], &(data.len() as u16 + 2).to_be_bytes(), data].concat()
    }

    fn exif(up: u8) -> Vec<u8> {
        [b"Exif\0\0II*\0\x08\0\0\0\x02\0\x0f\x01\x02\0\x04\0\0\0abcd\x12\x01\x03\0\x01\0\0\0", &[up, 0, 0, 0][..], SECRET].concat()
    }

    fn riff(parts: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
        parts.iter().for_each(|(n, d)| put(&mut out, n, d));
        let len = out.len() as u32 - 8;
        out[4..8].copy_from_slice(&len.to_le_bytes());
        out
    }

    /// One of each type, each with the secret in all the places it can be in.
    fn all() -> Vec<(Kind, Vec<u8>)> {
        let ihdr = [&300u32.to_be_bytes()[..], &200u32.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
        let png = [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &ihdr), chunk(b"eXIf", SECRET), chunk(b"tEXt", SECRET), chunk(b"zzZz", SECRET), chunk(b"IDAT", b"xy"), chunk(b"IEND", b""), SECRET.to_vec()].concat();
        let jfif = [&b"JFIF\0\x01\x02\0\0\x48\0\x48\x02\x02"[..], SECRET].concat();
        let sof = [8, 0, 200, 1, 44, 1, 1, 0x11, 0];
        let scan = [part(0xda, &[1, 1, 0, 0, 63, 0]), vec![1, 0xff, 0, 2, 0xff, 0xd3, 4]].concat();
        let jpeg = [vec![0xff, 0xd8], part(0xe0, &jfif), part(0xe1, &exif(6)), part(0xe2, SECRET), part(0xed, SECRET), part(0xfe, SECRET), part(0xdb, &[0; 65]), part(0xc0, &sof), scan, vec![0xff, 0xd9], SECRET.to_vec()].concat();
        let sub = [&[SECRET.len() as u8][..], SECRET, &[0]].concat();
        let gif = [&b"GIF89a\x2c\x01\xc8\0\0\0\0"[..], b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0", b"\x21\xfe", &sub, b"\x21\xff\x0bXMP DataXMP", &sub, b"\x21\xf9\x04\0\0\0\0\0", b"\x2c\0\0\0\0\x2c\x01\xc8\0\0\x02\x02ab\0", b"\x3b", SECRET].concat();
        let vp8x = [0x2c, 0, 0, 0, 43, 1, 0, 199, 0, 0];
        let frame = [&[0; 16][..], &riff(&[(b"VP8L", b"\x2f\0\0\0\0"), (b"evil", SECRET)])[12..]].concat();
        let webp = [riff(&[(b"VP8X", &vp8x), (b"ICCP", SECRET), (b"ANMF", &frame), (b"EXIF", SECRET), (b"XMP ", SECRET)]), SECRET.to_vec()].concat();
        vec![(Kind::Png, png), (Kind::Jpeg, jpeg), (Kind::Gif, gif), (Kind::Webp, webp)]
    }

    #[test]
    fn what_is_hidden_is_gone_and_the_size_is_known() {
        for (kind, b) in all() {
            assert!(b.windows(SECRET.len()).any(|w| w == SECRET));
            let p = picture(&b).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
            assert_eq!((p.kind, p.width, p.height), (kind, 300, 200));
            assert!(!p.bytes.windows(8).any(|w| w == &SECRET[..8]), "{kind:?}");
            // What is left is a picture of the same kind, and nothing more can be taken from it.
            assert_eq!(picture(&p.bytes).unwrap(), p, "{kind:?}");
        }
    }

    #[test]
    fn a_photo_stays_upright() {
        let (_, jpeg) = all().remove(1);
        let p = picture(&jpeg).unwrap();
        let at = p.bytes.windows(6).position(|w| w == b"Exif\0\0").unwrap();
        assert_eq!(orientation(&p.bytes[at..]), Some(6));
        assert_eq!(orientation(&exif(1)), None);
        assert!(!p.bytes.windows(4).any(|w| w == b"abcd"), "the camera");
    }

    #[test]
    fn half_a_picture_is_damaged() {
        for (kind, b) in all() {
            let whole = picture(&b).unwrap().bytes;
            for cut in 0..whole.len() {
                assert!(picture(&whole[..cut]).is_err(), "{kind:?} cut at {cut}");
            }
        }
        assert!(picture(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
    }

    #[test]
    fn webp_sizes() {
        let lossy = riff(&[(b"VP8 ", b"\0\0\0\x9d\x01\x2a\x2c\x01\xc8\x00")]);
        assert_eq!(picture(&lossy).map(|p| (p.width, p.height)).unwrap(), (300, 200));
        let bits = 299u32 | 199 << 14;
        let lossless = riff(&[(b"VP8L", &[&[0x2f][..], &bits.to_le_bytes()].concat())]);
        assert_eq!(picture(&lossless).map(|p| (p.width, p.height)).unwrap(), (300, 200));
    }
}
