//! Copies of pictures without what they say about themselves: where they were taken, when, and with
//! what. Nothing is written again that belongs to the picture, so it stays exactly as good.

/// The smallest thing a JPEG can have in it to say which way is up.
pub fn upright(way: u8) -> [u8; 36] {
    let mut b = *b"\xff\xe1\x00\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    b[28] = way;
    b
}

/// `None` for something that isn't a whole picture of this kind.
pub fn jpeg(b: &[u8], way: u8) -> Option<Vec<u8>> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut out = b[..2].to_vec();
    if way != 1 {
        out.extend(upright(way));
    }
    let mut at = 2;
    loop {
        if *b.get(at)? != 0xff {
            return None;
        }
        let kind = *b.get(at + 1)?;
        match kind {
            0xff => {
                at += 1;
                continue;
            }
            // Phones put a short film behind it, or a second picture. Those say as much.
            0xd9 => {
                out.extend([0xff, 0xd9]);
                return Some(out);
            }
            _ => {}
        }
        let len = u16::from_be_bytes([*b.get(at + 2)?, *b.get(at + 3)?]) as usize;
        let mut end = at + 2 + len.max(2);
        let body = b.get(at + 4..end)?;
        let keep = match kind {
            0xe0 => body.starts_with(b"JFIF\0"),
            // Without these two the colours would be wrong.
            0xe2 => body.starts_with(b"ICC_PROFILE\0"),
            0xee => body.starts_with(b"Adobe"),
            0xe1..=0xef | 0xfe => false,
            _ => true,
        };
        if kind == 0xda {
            // The picture itself goes on until there is something that can't be a part of it.
            while *b.get(end)? != 0xff || matches!(*b.get(end + 1)?, 0 | 0xd0..=0xd7 | 0xff) {
                end += 1;
            }
        }
        if keep {
            out.extend(&b[at..end]);
        }
        at = end;
    }
}

pub fn png(b: &[u8]) -> Option<Vec<u8>> {
    let start = b"\x89PNG\r\n\x1a\n";
    let mut out = b.strip_prefix(start).map(|_| start.to_vec())?;
    let mut at = start.len();
    loop {
        let len = u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
        let all = b.get(at..at.checked_add(len)?.checked_add(12)?)?;
        let kind = &all[4..8];
        if !matches!(kind, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME") {
            out.extend(all);
        }
        if kind == b"IEND" {
            return Some(out);
        }
        at += all.len();
    }
}
