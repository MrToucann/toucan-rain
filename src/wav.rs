//! Minimal RIFF/WAVE loader: PCM16, stereo, 48 kHz only.

use std::path::Path;
use std::sync::Arc;

pub type Clip = Arc<Vec<[f32; 2]>>;

/// Far above the longest sample shipped; guards against reading something absurd.
const MAX_BYTES: u64 = 32 << 20;
const PCM: u16 = 1;
const EXTENSIBLE: u16 = 0xFFFE;

/// None for anything missing, truncated or in another format.
pub fn load(path: &Path) -> Option<Clip> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    parse(&std::fs::read(path).ok()?)
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub fn parse(b: &[u8]) -> Option<Clip> {
    if b.get(0..4)? != b"RIFF" || b.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut at = 12;
    let mut format_ok = false;
    loop {
        let id = b.get(at..at + 4)?;
        let len = u32_at(b, at + 4)? as usize;
        let body = b.get(at + 8..(at + 8).checked_add(len)?)?;
        if id == b"fmt " {
            let tag = u16_at(body, 0)?;
            let pcm = tag == PCM || (tag == EXTENSIBLE && u16_at(body, 24)? == PCM);
            format_ok = pcm
                && u16_at(body, 2)? == 2
                && u32_at(body, 4)? == 48_000
                && u16_at(body, 14)? == 16;
            if !format_ok {
                return None;
            }
        } else if id == b"data" {
            if !format_ok || len < 4 {
                return None;
            }
            let sample = |s: &[u8]| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32_768.0;
            let frames = body
                .as_chunks::<4>()
                .0
                .iter()
                .map(|f| [sample(&f[..2]), sample(&f[2..])])
                .collect();
            return Some(Arc::new(frames));
        }
        // Chunks are padded to even lengths.
        at += 8 + len + (len & 1);
    }
}

#[cfg(test)]
pub fn encode(frames: &[[i16; 2]]) -> Vec<u8> {
    let data = (frames.len() * 4) as u32;
    let mut b = b"RIFF".to_vec();
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    for v in [PCM, 2] {
        b.extend(v.to_le_bytes());
    }
    for v in [48_000u32, 192_000] {
        b.extend(v.to_le_bytes());
    }
    for v in [4u16, 16] {
        b.extend(v.to_le_bytes());
    }
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    b.extend(frames.iter().flatten().flat_map(|s| s.to_le_bytes()));
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stereo_pcm16() {
        let clip = parse(&encode(&[[16_384, -16_384], [0, 32_767]])).unwrap();
        assert_eq!(clip.len(), 2);
        assert_eq!(clip[0], [0.5, -0.5]);
    }

    #[test]
    fn rejects_corrupt_files() {
        let good = encode(&[[1, 2]; 8]);
        assert!(parse(&[]).is_none());
        assert!(parse(&good[..good.len() - 3]).is_none());
        // Magic, format tag, channels, rate, bit depth.
        for at in [0, 8, 20, 22, 24, 34] {
            let mut bad = good.clone();
            bad[at] ^= 0x5A;
            assert!(parse(&bad).is_none(), "{at}");
        }
        assert!(load(Path::new("/nonexistent/x.wav")).is_none());
    }
}
