//! Writes pictures as PNG files.

use std::io::{self, Write};

use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};

/// Encodes premultiplied BGRA pixels. Opaque pictures are stored without an alpha channel.
pub fn encode(w: u32, h: u32, px: &[u32]) -> io::Result<Vec<u8>> {
    let opaque = px.iter().all(|p| p >> 24 == 255);
    let n = if opaque { 3 } else { 4 };
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    let mut prev = vec![0u8; w as usize * n];
    let mut row = vec![0u8; w as usize * n];
    let mut line = vec![0u8; w as usize * n + 1];
    for y in 0..h as usize {
        for (x, p) in px[y * w as usize..][..w as usize].iter().enumerate() {
            let a = p >> 24;
            let c = |s: u32| if a == 0 { 0 } else { (((p >> s & 255) * 255 + a / 2) / a).min(255) as u8 };
            row[x * n] = c(16);
            row[x * n + 1] = c(8);
            row[x * n + 2] = c(0);
            if !opaque {
                row[x * n + 3] = a as u8;
            }
        }
        // "Up" suits screens and photos alike, and is quick to work out.
        line[0] = 2;
        for (i, (a, b)) in row.iter().zip(&prev).enumerate() {
            line[i + 1] = a.wrapping_sub(*b);
        }
        z.write_all(&line)?;
        std::mem::swap(&mut row, &mut prev);
    }
    let data = z.finish()?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = Vec::new();
    head.extend_from_slice(&w.to_be_bytes());
    head.extend_from_slice(&h.to_be_bytes());
    head.extend_from_slice(&[8, if opaque { 2 } else { 6 }, 0, 0, 0]);
    for (kind, body) in [(b"IHDR", &head), (b"IDAT", &data), (b"IEND", &Vec::new())] {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut crc = Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    Ok(out)
}
