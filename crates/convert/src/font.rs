//! WOFF 1.0 stores SFNT tables separately with optional zlib compression.
use super::*;
use std::io::{Read, Write};
fn n(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(b.get(at..at + 4).ok_or_else(bad)?.try_into().map_err(|_| bad())?))
}
fn set(b: &mut [u8], i: usize, x: u32) {
    b[i..i + 4].copy_from_slice(&x.to_be_bytes())
}
fn checksum(bytes: &[u8]) -> u32 {
    bytes.chunks_exact(4).fold(0u32, |v, p| v.wrapping_add(u32::from_be_bytes([p[0], p[1], p[2], p[3]])))
}
pub fn convert(src: &Path, out: &Path, e: &str) -> Result<()> {
    if src.metadata()?.len() > 256 << 20 {
        return Err(bad());
    }
    let data = fs::read(src)?;
    let pack = e == "woff";
    let flavor = n(&data, if pack { 0 } else { 4 })?;
    if !matches!(flavor, 0x4f54544f | 0x00010000 | 0x74727565) || !pack && !data.starts_with(b"wOFF") {
        return Err(Error::Unsupported);
    }
    let count = (n(&data, if pack { 4 } else { 12 })? >> 16) as usize;
    if count == 0 || count > 4095 {
        return Err(bad());
    }
    let mut sfnt = 12 + 16 * count;
    let mut b = vec![0; if pack { 44 + 20 * count } else { sfnt }];
    if pack {
        set(&mut b, 0, 0x774f4646);
        set(&mut b, 4, flavor);
        set(&mut b, 12, (count as u32) << 16);
        set(&mut b, 20, 1 << 16)
    } else {
        set(&mut b, 0, flavor);
        let log = count.ilog2();
        let power = 16 << log;
        set(&mut b, 4, ((count as u32) << 16) | power);
        set(&mut b, 8, (log << 16) | (count as u32 * 16 - power));
    }
    let mut head = None;
    for i in 0..count {
        let pos = if pack { 12 + 16 * i } else { 44 + 20 * i };
        let dst = if pack { 44 + 20 * i } else { 12 + 16 * i };
        let tag = n(&data, pos)?;
        let off = n(&data, pos + if pack { 8 } else { 4 })? as usize;
        let len = n(&data, pos + 12)? as usize;
        let stored = if pack { len } else { n(&data, pos + 8)? as usize };
        let sum = n(&data, pos + if pack { 4 } else { 16 })?;
        sfnt += len.next_multiple_of(4);
        if sfnt > 256 << 20 || stored > len {
            return Err(bad());
        }
        let bytes = data.get(off..off + stored).ok_or_else(bad)?;
        let at = b.len();
        set(&mut b, dst, tag);
        set(&mut b, dst + 12, len as u32);
        if pack {
            let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
            z.write_all(bytes)?;
            let compressed = z.finish()?;
            let payload = if compressed.len() < len { &compressed[..] } else { bytes };
            set(&mut b, dst + 4, at as u32);
            set(&mut b, dst + 8, payload.len() as u32);
            set(&mut b, dst + 16, sum);
            b.extend(payload)
        } else {
            set(&mut b, dst + 4, sum);
            set(&mut b, dst + 8, at as u32);
            if stored < len {
                flate2::read::ZlibDecoder::new(bytes).take(len as u64 + 1).read_to_end(&mut b)?;
                if b.len() - at != len {
                    return Err(bad());
                }
            } else {
                b.extend(bytes)
            }
            if tag == 0x68656164 {
                if len < 12 {
                    return Err(bad());
                }
                head = Some(at + 8);
                set(&mut b, at + 8, 0)
            }
        }
        b.resize(b.len().next_multiple_of(4), 0)
    }
    if pack {
        let len = b.len() as u32;
        set(&mut b, 8, len);
        set(&mut b, 16, sfnt as u32)
    } else {
        let value = 0xb1b0afbau32.wrapping_sub(checksum(&b));
        set(&mut b, head.ok_or_else(bad)?, value)
    }
    fs::write(out, b)?;
    Ok(())
}
