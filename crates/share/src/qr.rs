use super::Qr;

// ISO/IEC 18004 level M: data codewords, block count, check bytes per block.
const M: [(usize, usize, usize); 40] = [
    (16, 1, 10),
    (28, 1, 16),
    (44, 1, 26),
    (64, 2, 18),
    (86, 2, 24),
    (108, 4, 16),
    (124, 4, 18),
    (154, 4, 22),
    (182, 5, 22),
    (216, 5, 26),
    (254, 5, 30),
    (290, 8, 22),
    (334, 9, 22),
    (365, 9, 24),
    (415, 10, 24),
    (453, 10, 28),
    (507, 11, 28),
    (563, 13, 26),
    (627, 14, 26),
    (669, 16, 26),
    (714, 17, 26),
    (782, 17, 28),
    (860, 18, 28),
    (914, 20, 28),
    (1000, 21, 28),
    (1062, 23, 28),
    (1128, 25, 28),
    (1193, 26, 28),
    (1267, 28, 28),
    (1373, 29, 28),
    (1455, 31, 28),
    (1541, 33, 28),
    (1631, 35, 28),
    (1725, 37, 28),
    (1812, 38, 28),
    (1914, 40, 28),
    (1992, 43, 28),
    (2102, 45, 28),
    (2216, 47, 28),
    (2334, 49, 28),
];

/// Byte mode, level M, no quiet zone. Returns None above 2331 bytes.
pub fn qr(text: &str) -> Option<Qr> {
    let version = 1 + M
        .iter()
        .enumerate()
        .position(|(i, &(cap, _, _))| text.len() <= cap - if i < 9 { 2 } else { 3 })?;
    let mut data = Vec::new();
    let len = text.len();
    if version < 10 {
        data.push(0x40 | (len >> 4) as u8)
    } else {
        data.extend([0x40 | (len >> 12) as u8, (len >> 4) as u8])
    }
    let mut tail = (len as u8) << 4;
    for b in text.bytes() {
        data.push(tail | b >> 4);
        tail = b << 4
    }
    data.push(tail);
    data.extend(
        [236, 17]
            .into_iter()
            .cycle()
            .take(M[version - 1].0 - data.len()),
    );
    Some(symbol(version, &data))
}

fn mul(mut x: u8, mut y: u8) -> u8 {
    let mut r = 0;
    while y != 0 {
        if y & 1 != 0 {
            r ^= x
        }
        x = (x << 1) ^ if x >= 128 { 0x1d } else { 0 };
        y >>= 1;
    }
    r
}
fn interleave(data: &[u8], count: usize, ec: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1;
    for _ in 0..ec {
        poly.push(0);
        for i in (1..poly.len()).rev() {
            poly[i] ^= mul(poly[i - 1], root)
        }
        root = mul(root, 2);
    }
    let mut result = vec![0; data.len() + count * ec];
    let short = data.len() / count;
    let first_long = count - data.len() % count;
    let mut at = 0;
    for block in 0..count {
        let n = short + usize::from(block >= first_long);
        let mut rem = vec![0; ec];
        for (i, &b) in data[at..at + n].iter().enumerate() {
            let index = if i < short {
                i * count + block
            } else {
                i * count + block - first_long
            };
            result[index] = b;
            let lead = rem[0] ^ b;
            rem.rotate_left(1);
            rem[ec - 1] = 0;
            for (slot, &k) in rem.iter_mut().zip(&poly[1..]) {
                *slot ^= mul(lead, k)
            }
        }
        for (i, b) in rem.into_iter().enumerate() {
            result[data.len() + i * count + block] = b
        }
        at += n;
    }
    result
}

fn bch(value: usize, bits: usize, poly: usize) -> usize {
    let mut rem = value << bits;
    for i in (0..6).rev() {
        if rem & (1 << (bits + i)) != 0 {
            rem ^= poly << i
        }
    }
    (value << bits) | rem
}

fn format(n: usize, mask: usize, mut put: impl FnMut(usize, usize, bool)) {
    let code = bch(mask, 10, 0x537) ^ 0x5412;
    for i in 0..15 {
        let bit = code & (1 << i) != 0;
        match i {
            0..=5 => put(8, i, bit),
            6 => put(8, 7, bit),
            7 => put(8, 8, bit),
            8 => put(7, 8, bit),
            _ => put(14 - i, 8, bit),
        }
        if i < 8 {
            put(n - 1 - i, 8, bit)
        } else {
            put(8, n - 15 + i, bit)
        }
    }
    put(8, n - 8, true);
}

fn layout(v: usize) -> Vec<Option<bool>> {
    let n = 17 + 4 * v;
    let mut out = vec![None; n * n];
    let mut put = |x: usize, y: usize, dark| out[y * n + x] = Some(dark);
    for i in 0..n {
        put(i, 6, i % 2 == 0);
        put(6, i, i % 2 == 0)
    }
    for (cx, cy) in [(3usize, 3usize), (3, n - 4), (n - 4, 3)] {
        for y in cy.saturating_sub(4)..=(cy + 4).min(n - 1) {
            for x in cx.saturating_sub(4)..=(cx + 4).min(n - 1) {
                put(x, y, !matches!(x.abs_diff(cx).max(y.abs_diff(cy)), 2 | 4))
            }
        }
    }
    if v >= 2 {
        let count = v / 7 + 2;
        let step = if v == 32 {
            26
        } else {
            (n - 13).div_ceil(2 * (count - 1)) * 2
        };
        let center = |i| {
            if i == 0 {
                6
            } else {
                n - 7 - step * (count - 1 - i)
            }
        };
        for i in 0..count {
            for j in 0..count {
                if (i == 0 && (j == 0 || j == count - 1)) || (j == 0 && i == count - 1) {
                    continue;
                }
                let (cx, cy) = (center(i), center(j));
                for y in cy - 2..=cy + 2 {
                    for x in cx - 2..=cx + 2 {
                        put(x, y, x.abs_diff(cx).max(y.abs_diff(cy)) != 1)
                    }
                }
            }
        }
    }
    if v >= 7 {
        let code = bch(v, 12, 0x1f25);
        for i in 0..18 {
            let (a, b) = (i / 3, n - 11 + i % 3);
            put(a, b, code >> i & 1 != 0);
            put(b, a, code >> i & 1 != 0);
        }
    }
    format(n, 0, put);
    out
}
fn masked(m: usize, x: usize, y: usize) -> bool {
    (match m {
        0 => (x + y) % 2,
        1 => y % 2,
        2 => x % 3,
        3 => (x + y) % 3,
        4 => (x / 3 + y / 2) % 2,
        5 => x * y % 2 + x * y % 3,
        6 => (x * y % 2 + x * y % 3) % 2,
        _ => ((x + y) % 2 + x * y % 3) % 2,
    }) == 0
}

fn symbol(v: usize, data: &[u8]) -> Qr {
    with_masks(v, data, 0..8)
}
fn with_masks(v: usize, data: &[u8], masks: std::ops::Range<usize>) -> Qr {
    let (_, count, ec) = M[v - 1];
    let stream = interleave(data, count, ec);
    let n = 17 + 4 * v;
    let fixed = layout(v);
    let mut raw: Vec<bool> = fixed.iter().map(|m| m.unwrap_or(false)).collect();
    let mut k = 0;
    for (i, right) in (2..n).rev().step_by(2).enumerate() {
        let right = if right <= 6 { right - 1 } else { right };
        for row in 0..n {
            let y = if i % 2 == 0 { n - 1 - row } else { row };
            for x in [right, right - 1] {
                if fixed[y * n + x].is_none() {
                    raw[y * n + x] = stream.get(k / 8).is_some_and(|b| b & (128 >> (k % 8)) != 0);
                    k += 1;
                }
            }
        }
    }
    debug_assert_eq!(k / 8, stream.len());
    let mut best = Qr {
        size: n,
        dark: Vec::new(),
    };
    let mut score = usize::MAX;
    for mask in masks {
        let mut bits = raw.clone();
        for (i, b) in bits.iter_mut().enumerate() {
            if fixed[i].is_none() {
                *b ^= masked(mask, i % n, i / n)
            }
        }
        format(n, mask, |x, y, b| bits[y * n + x] = b);
        let cost = penalty(&bits, n);
        if cost < score {
            score = cost;
            best.dark = bits;
        }
    }
    best
}

fn penalty(bits: &[bool], n: usize) -> usize {
    let dark = bits.iter().filter(|&&b| b).count();
    let mut cost = (20 * dark).abs_diff(10 * n * n) / (n * n) * 10;
    for y in 1..n {
        for x in 1..n {
            let i = y * n + x;
            if bits[i] == bits[i - 1] && bits[i] == bits[i - n] && bits[i] == bits[i - n - 1] {
                cost += 3
            }
        }
    }
    let mut runs = Vec::with_capacity(n + 2);
    for vertical in [false, true] {
        for i in 0..n {
            runs.clear();
            let mut color = false;
            let mut len = 0;
            for j in 0..n {
                let dark = bits[if vertical { j * n + i } else { i * n + j }];
                if dark != color {
                    runs.push(len);
                    color = dark;
                    len = 0
                }
                len += 1;
                if len >= 5 {
                    cost += if len == 5 { 3 } else { 1 }
                }
            }
            runs.push(len);
            if color {
                runs.push(0)
            }
            // A finder-like ratio can extend to the light margin outside the symbol.
            runs[0] += n;
            let end = runs.len() - 1;
            runs[end] += n;
            for group in runs.windows(7).step_by(2) {
                let s = group[1];
                if group[2..6] == [s, s * 3, s, s] {
                    if group[0] >= 4 * s && group[6] >= s {
                        cost += 40
                    }
                    if group[6] >= 4 * s && group[0] >= s {
                        cost += 40
                    }
                }
            }
        }
    }
    cost
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn annex_i() {
        // ISO/IEC 18004:2015 Annex I.2 (01234567, numeric mode, mask 010).
        let mut data = vec![16, 32, 12, 86, 97, 128];
        data.extend([236, 17].repeat(5));
        let expected = [
            2083711, 1068865, 1527901, 1529949, 1529693, 1069377, 2086271, 4864, 1558908, 177452,
            289439, 67644, 258704, 6092, 2084192, 1071045, 1528108, 1530144, 1529492, 1065014,
            2088596,
        ];
        let code = with_masks(1, &data, 2..3);
        let rows: Vec<u32> = code
            .dark
            .chunks(21)
            .map(|row| row.iter().fold(0, |v, &b| (v << 1) | b as u32))
            .collect();
        assert_eq!(rows, expected);
    }
    fn decode(code: Qr) -> Vec<u8> {
        let n = code.size;
        let v = (n - 17) / 4;
        let mut info = 0;
        for i in 0..15 {
            let index = if i < 8 {
                9 * n - 1 - i
            } else {
                (n - 15 + i) * n + 8
            };
            info |= (code.dark[index] as usize) << i;
        }
        let m = [
            0x5412, 0x5125, 0x5e7c, 0x5b4b, 0x45f9, 0x40ce, 0x4f97, 0x4aa0,
        ]
        .iter()
        .position(|&a| a == info)
        .expect("bad format");
        let fixed = layout(v);
        let mut stream = Vec::new();
        let mut up = true;
        let mut x = n - 1;
        while x > 0 {
            if x == 6 {
                x -= 1
            }
            for j in 0..n {
                let y = if up { n - 1 - j } else { j };
                for col in [x, x - 1] {
                    let i = y * n + col;
                    if fixed[i].is_none() {
                        stream.push(code.dark[i] ^ masked(m, col, y))
                    }
                }
            }
            up = !up;
            x = x.saturating_sub(2);
        }
        let bytes: Vec<u8> = stream
            .chunks_exact(8)
            .map(|bits| bits.iter().fold(0, |a, &b| 2 * a + b as u8))
            .collect();
        let (cap, count, ec) = M[v - 1];
        assert_eq!(bytes.len(), cap + count * ec);
        let mut blocks = vec![vec![]; count];
        let mut iter = bytes.into_iter();
        for _ in 0..cap / count {
            for b in &mut blocks {
                b.push(iter.next().unwrap())
            }
        }
        for b in blocks.iter_mut().skip(count - cap % count) {
            b.push(iter.next().unwrap())
        }
        let data: Vec<_> = blocks.concat();
        for _ in 0..ec {
            for b in &mut blocks {
                b.push(iter.next().unwrap())
            }
        }
        for block in blocks {
            let mut x = 1;
            for _ in 0..ec {
                assert_eq!(block.iter().fold(0, |r, &b| mul(r, x) ^ b), 0);
                x = mul(x, 2);
            }
        }
        assert_eq!(data[0] >> 4, 4);
        let raw: Vec<u8> = data.windows(2).map(|w| w[0] << 4 | w[1] >> 4).collect();
        let (start, len) = if v < 10 {
            (1, raw[0] as usize)
        } else {
            (2, u16::from_be_bytes([raw[0], raw[1]]) as usize)
        };
        raw[start..start + len].to_vec()
    }
    #[test]
    fn decode_all_versions() {
        for (i, &(cap, _, _)) in M.iter().enumerate() {
            let len = cap - if i < 9 { 2 } else { 3 };
            let text: String = (0..len)
                .map(|n| (33 + (n * 13 % 90) as u8) as char)
                .collect();
            let code = qr(&text).unwrap();
            assert_eq!(code.size, 21 + 4 * i);
            assert_eq!(decode(code), text.as_bytes());
        }
        assert!(qr(&"a".repeat(2332)).is_none());
        assert_eq!(decode(qr("夏").unwrap()), "夏".as_bytes());
    }
}
