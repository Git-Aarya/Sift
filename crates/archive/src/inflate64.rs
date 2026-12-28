//! Deflate64, which Explorer uses in ZIP files for anything larger than 2 GB, and few other
//! programs can read. It is Deflate with a window twice as large and longer matches.

use std::io::{self, BufRead, Read};

const WINDOW: usize = 1 << 16;
/// The first length for each code from 257 on, and how many more bits say how much is added.
const LENGTHS: [(u16, u8); 29] = [
    (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0), (11, 1), (13, 1), (15, 1), (17, 1), (19, 2), (23, 2), (27, 2), (31, 2),
    (35, 3), (43, 3), (51, 3), (59, 3), (67, 4), (83, 4), (99, 4), (115, 4), (131, 5), (163, 5), (195, 5), (227, 5), (3, 16),
];
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn damaged() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// The first distance for a code, and how many more bits say how much is added.
fn distance(code: usize) -> (usize, u32) {
    if code < 4 {
        return (code + 1, 0);
    }
    let bits = code as u32 / 2 - 1;
    (((2 + code % 2) << bits) + 1, bits)
}

/// A Huffman code: how many symbols there are of each length, and the symbols in order.
struct Code {
    counts: [u16; 16],
    symbols: Vec<u16>,
    /// What the next ten bits stand for: the symbol, and in the lowest four bits how many of them
    /// it takes. Nothing for longer ones, which are rare.
    quick: [u16; 1 << QUICK],
}
const QUICK: u32 = 10;
impl Code {
    fn new(lengths: &[u8]) -> io::Result<Code> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1
        }
        counts[0] = 0;
        let mut left = 1i32;
        for &n in &counts[1..] {
            left = left * 2 - n as i32;
            if left < 0 {
                return Err(damaged());
            }
        }
        let mut at = [0usize; 16];
        for i in 1..16 {
            at[i] = at[i - 1] + counts[i - 1] as usize
        }
        let mut symbols = vec![0; counts.iter().map(|n| *n as usize).sum()];
        let mut next = [0u32; 16];
        for i in 1..16 {
            next[i] = (next[i - 1] + counts[i - 1] as u32) << 1
        }
        let mut quick = [0; 1 << QUICK];
        for (i, &l) in lengths.iter().enumerate().filter(|(_, l)| **l > 0) {
            symbols[at[l as usize]] = i as u16;
            at[l as usize] += 1;
            let code = next[l as usize].reverse_bits() >> (32 - l as u32);
            next[l as usize] += 1;
            if l as u32 <= QUICK {
                quick[code as usize..].iter_mut().step_by(1 << l).for_each(|q| *q = (i as u16) << 4 | l as u16)
            }
        }
        Ok(Code { counts, symbols, quick })
    }
}

enum State {
    /// Before the next block. `true` when there is none.
    Between(bool),
    Stored(usize),
    Coded,
}

pub struct Inflate64<R> {
    input: R,
    bits: u64,
    count: u32,
    window: Box<[u8; WINDOW]>,
    /// How many bytes came out in all, which also says where in the window the next one goes.
    done: u64,
    /// The last block is being read.
    last: bool,
    state: State,
    codes: Option<(Code, Code)>,
    /// What is left of a match: how long, and how far back.
    copy: (usize, usize),
}

impl<R: BufRead> Inflate64<R> {
    pub fn new(input: R) -> Self {
        Inflate64 { input, bits: 0, count: 0, window: vec![0; WINDOW].into_boxed_slice().try_into().unwrap(), done: 0, last: false, state: State::Between(false), codes: None, copy: (0, 0) }
    }

    fn fill(&mut self) -> io::Result<()> {
        while self.count <= 48 {
            let b = self.input.fill_buf()?;
            let n = ((63 - self.count) / 8).min(b.len() as u32);
            if n == 0 {
                break;
            }
            let v = b[..n as usize].iter().rev().fold(0, |v, b| v << 8 | *b as u64);
            self.input.consume(n as usize);
            self.bits |= v << self.count;
            self.count += n * 8
        }
        Ok(())
    }
    fn take(&mut self, n: u32) -> io::Result<usize> {
        if self.count < n {
            self.fill()?;
            if self.count < n {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        let v = self.bits & ((1 << n) - 1);
        self.bits >>= n;
        self.count -= n;
        Ok(v as usize)
    }
    fn symbol(&mut self, which: impl Fn(&Self) -> &Code) -> io::Result<usize> {
        if self.count < 15 {
            self.fill()?
        }
        let code = which(self);
        let quick = code.quick[self.bits as usize & ((1 << QUICK) - 1)];
        let len = quick as u32 & 15;
        if len > 0 && len <= self.count {
            self.bits >>= len;
            self.count -= len;
            return Ok(quick as usize >> 4);
        }
        let (mut value, mut first, mut index) = (0i32, 0i32, 0i32);
        let mut found = None;
        for len in 1..16.min(self.count as usize + 1) {
            value |= (self.bits >> (len - 1) & 1) as i32;
            let n = code.counts[len] as i32;
            if value - n < first {
                found = Some((len as u32, code.symbols[(index + value - first) as usize]));
                break;
            }
            index += n;
            first = (first + n) << 1;
            value <<= 1
        }
        let (len, symbol) = found.ok_or_else(damaged)?;
        self.bits >>= len;
        self.count -= len;
        Ok(symbol as usize)
    }

    fn block(&mut self) -> io::Result<()> {
        self.last = self.take(1)? == 1;
        match self.take(2)? {
            0 => {
                self.take(self.count % 8)?;
                let (len, check) = (self.take(16)?, self.take(16)?);
                if len != !check & 0xffff {
                    return Err(damaged());
                }
                self.state = State::Stored(len)
            }
            1 => {
                let mut lengths = [8u8; 288];
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                self.codes = Some((Code::new(&lengths)?, Code::new(&[5; 32])?));
                self.state = State::Coded
            }
            2 => {
                let (all, far, short) = (self.take(5)? + 257, self.take(5)? + 1, self.take(4)? + 4);
                let mut lengths = [0u8; 320];
                for &i in &ORDER[..short] {
                    lengths[i] = self.take(3)? as u8
                }
                let code = Code::new(&lengths[..19])?;
                self.codes = Some((code, Code::new(&[])?));
                let mut lengths = [0u8; 320];
                let mut i = 0;
                while i < all + far {
                    let symbol = self.symbol(|s| &s.codes.as_ref().unwrap().0)?;
                    let (value, times) = match symbol {
                        0..=15 => (symbol as u8, 1),
                        16 if i > 0 => (lengths[i - 1], 3 + self.take(2)?),
                        17 => (0, 3 + self.take(3)?),
                        18 => (0, 11 + self.take(7)?),
                        _ => return Err(damaged()),
                    };
                    lengths.get_mut(i..i + times).filter(|_| i + times <= all + far).ok_or_else(damaged)?.fill(value);
                    i += times
                }
                if lengths[256] == 0 {
                    return Err(damaged());
                }
                self.codes = Some((Code::new(&lengths[..all])?, Code::new(&lengths[all..all + far])?));
                self.state = State::Coded
            }
            _ => return Err(damaged()),
        }
        Ok(())
    }

    fn put(&mut self, b: u8, out: &mut [u8], at: &mut usize) {
        self.window[self.done as usize % WINDOW] = b;
        self.done += 1;
        out[*at] = b;
        *at += 1
    }
}

impl<R: BufRead> Read for Inflate64<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut at = 0;
        while at < out.len() {
            while self.copy.0 > 0 && at < out.len() {
                self.copy.0 -= 1;
                let b = self.window[(self.done as usize + WINDOW - self.copy.1) % WINDOW];
                self.put(b, out, &mut at)
            }
            if at == out.len() {
                break;
            }
            match self.state {
                State::Between(true) => break,
                State::Between(false) => self.block()?,
                State::Stored(0) => self.state = State::Between(self.last),
                State::Stored(n) => {
                    let b = self.take(8)? as u8;
                    self.put(b, out, &mut at);
                    self.state = State::Stored(n - 1)
                }
                State::Coded => match self.symbol(|s| &s.codes.as_ref().unwrap().0)? {
                    b @ 0..=255 => self.put(b as u8, out, &mut at),
                    256 => self.state = State::Between(self.last),
                    code => {
                        let &(length, more) = LENGTHS.get(code - 257).ok_or_else(damaged)?;
                        let length = length as usize + self.take(more as u32)?;
                        let code = self.symbol(|s| &s.codes.as_ref().unwrap().1)?;
                        let (far, more) = distance(code);
                        let far = far + self.take(more)?;
                        if far as u64 > self.done || far > WINDOW {
                            return Err(damaged());
                        }
                        self.copy = (length, far)
                    }
                },
            }
        }
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        // The numbers in the description of the format.
        assert_eq!([0, 3, 4, 5, 6, 29, 30, 31].map(distance), [(1, 0), (4, 0), (5, 1), (7, 1), (9, 2), (24577, 13), (32769, 14), (49153, 14)]);
        // Below the longest length and distance it is the same as Deflate, so what that makes can be
        // read too, as long as no match is 258 long.
        use std::io::Write;
        let mut seed = 7u32;
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                if i % 97 < 60 { (i % 97) as u8 } else { (seed >> 20) as u8 }
            })
            .collect();
        for level in [0, 1, 9] {
            let mut z = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::new(level));
            z.write_all(&data).unwrap();
            let packed = z.finish().unwrap();
            let mut out = vec![];
            Inflate64::new(&packed[..]).read_to_end(&mut out).unwrap();
            assert!(out == data, "level {level}");
            // Whatever is wrong with it, it ends.
            for i in (0..packed.len()).step_by(packed.len() / 40 + 1) {
                let mut bad = packed.clone();
                bad[i] ^= 0x55;
                let _ = Inflate64::new(&bad[..]).take(1 << 20).read_to_end(&mut vec![]);
                assert!(Inflate64::new(&packed[..i]).read_to_end(&mut vec![]).is_err());
            }
        }
    }

    #[test]
    fn long_matches() {
        // Written by hand: a fixed block with "a", and then one match of 3 + 60000 bytes, 1 back.
        let mut bits: Vec<bool> = vec![true, true, false];
        let mut code = |v: u32, n: u32| (0..n).rev().for_each(|i| bits.push(v >> i & 1 == 1));
        code(0x30 + b'a' as u32, 8);
        code(0b11000000 + 285 - 280, 8);
        let mut plain = |v: u32, n: u32| (0..n).for_each(|i| bits.push(v >> i & 1 == 1));
        plain(60000, 16);
        plain(0, 5);
        plain(0, 7);
        let packed: Vec<u8> = bits.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | (*v as u8) << i)).collect();
        let mut out = vec![];
        Inflate64::new(&packed[..]).read_to_end(&mut out).unwrap();
        assert!(out.len() == 60004 && out.iter().all(|b| *b == b'a'));
    }
}
