//! ZIP interoperability. WinZip AE uses a little-endian counter starting at one
//! and authenticates the ciphertext, excluding the salt and password verifier.
use super::*;
use windows::Win32::Security::Cryptography::*;
fn wrong() -> Error {
    Error::Password { wrong: true }
}
fn erase(data: &mut [u8]) {
    for b in data {
        unsafe { std::ptr::write_volatile(b, 0) }
    }
}
pub struct Aes {
    key: BCRYPT_KEY_HANDLE,
    mac: BCRYPT_HASH_HANDLE,
    counter: u128,
    mask: [u8; 16],
    used: usize,
}
impl Drop for Aes {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.mac);
            let _ = BCryptDestroyKey(self.key);
        }
        erase(&mut self.mask)
    }
}
impl Aes {
    fn init(pass: &str, salt: &[u8]) -> Result<(Self, [u8; 2])> {
        let n = salt.len() * 2;
        if !matches!(n, 16 | 24 | 32) {
            return Err(bad());
        }
        let mut material = vec![0; n * 2 + 2];
        let mut aes = Self {
            key: Default::default(),
            mac: Default::default(),
            counter: 1,
            mask: [0; 16],
            used: 16,
        };
        let result = (|| unsafe {
            BCryptDeriveKeyPBKDF2(
                BCRYPT_HMAC_SHA1_ALG_HANDLE,
                Some(pass.as_bytes()),
                Some(salt),
                1000,
                &mut material,
                0,
            )
            .ok()
            .map_err(|_| bad())?;
            BCryptGenerateSymmetricKey(
                BCRYPT_AES_ECB_ALG_HANDLE,
                &mut aes.key,
                None,
                &material[..n],
                0,
            )
            .ok()
            .map_err(|_| bad())?;
            BCryptCreateHash(
                BCRYPT_HMAC_SHA1_ALG_HANDLE,
                &mut aes.mac,
                None,
                Some(&material[n..2 * n]),
                0,
            )
            .ok()
            .map_err(|_| bad())?;
            Ok((aes, [material[2 * n], material[2 * n + 1]]))
        })();
        erase(&mut material);
        result
    }
    pub fn new(w: &mut impl Write, pass: &str) -> Result<Self> {
        let mut salt = [0; 16];
        unsafe {
            BCryptGenRandom(None, &mut salt, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
                .ok()
                .map_err(|_| bad())?
        }
        let (aes, check) = Self::init(pass, &salt)?;
        w.write_all(&salt)?;
        w.write_all(&check)?;
        Ok(aes)
    }
    pub fn open(r: &mut impl Read, pass: &str, len: usize) -> Result<Self> {
        let mut salt = vec![0; len];
        r.read_exact(&mut salt)?;
        let mut check = [0; 2];
        r.read_exact(&mut check)?;
        let (aes, v) = Self::init(pass, &salt)?;
        if check != v {
            return Err(wrong());
        }
        Ok(aes)
    }
    fn mac(&self, data: &[u8]) -> Result<()> {
        unsafe { BCryptHashData(self.mac, data, 0).ok().map_err(|_| bad()) }
    }
    pub fn crypt(&mut self, data: &mut [u8], encrypt: bool) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if !encrypt {
            self.mac(data)?
        }
        let mut rest = &mut data[..];
        if self.used < 16 {
            let take = rest.len().min(16 - self.used);
            for (v, m) in rest[..take].iter_mut().zip(&self.mask[self.used..]) {
                *v ^= *m
            }
            self.used += take;
            rest = &mut rest[take..]
        }
        for block in rest.chunks_mut(65536) {
            let n = block.len().next_multiple_of(16);
            let mut ctr = vec![0; n];
            let mut mask = vec![0; n];
            for b in ctr.chunks_exact_mut(16) {
                b.copy_from_slice(&self.counter.to_le_bytes());
                self.counter += 1
            }
            let mut len = 0;
            unsafe {
                BCryptEncrypt(
                    self.key,
                    Some(&ctr),
                    None,
                    None,
                    Some(&mut mask),
                    &mut len,
                    BCRYPT_FLAGS(0),
                )
                .ok()
                .map_err(|_| bad())?
            }
            if len as usize != n {
                return Err(bad());
            }
            for (b, m) in block.iter_mut().zip(&mask) {
                *b ^= *m
            }
            self.mask.copy_from_slice(&mask[n - 16..]);
            self.used = 16 - (n - block.len());
            erase(&mut mask)
        }
        if encrypt {
            self.mac(data)?
        }
        Ok(())
    }
    pub fn finish(self) -> Result<[u8; 10]> {
        let mut tag = [0; 20];
        unsafe {
            BCryptFinishHash(self.mac, &mut tag, 0)
                .ok()
                .map_err(|_| bad())?
        }
        tag[..10].try_into().map_err(|_| bad())
    }
    pub fn verify(self, reader: &mut impl Read) -> Result<()> {
        let mut expected = [0; 10];
        reader.read_exact(&mut expected)?;
        let actual = self.finish()?;
        if actual
            .iter()
            .zip(expected)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
        {
            return Err(wrong());
        }
        Ok(())
    }
}
// Traditional ZIP is supported only for reading existing files.
pub struct Legacy([u32; 3]);
impl Legacy {
    fn update(&mut self, b: u8) {
        fn crc(x: u32, b: u8) -> u32 {
            let mut v = x ^ b as u32;
            for _ in 0..8 {
                v = (v >> 1) ^ if v & 1 != 0 { 0xedb88320 } else { 0 }
            }
            v
        }
        let [a, b1, c] = &mut self.0;
        *a = crc(*a, b);
        *b1 = b1
            .wrapping_add(*a & 255)
            .wrapping_mul(134775813)
            .wrapping_add(1);
        *c = crc(*c, (*b1 >> 24) as u8)
    }
    pub fn open(r: &mut impl Read, pass: &str, check: u8) -> Result<Self> {
        let mut key = Self([0x12345678, 0x23456789, 0x34567890]);
        for b in pass.bytes() {
            key.update(b)
        }
        let mut header = [0; 12];
        r.read_exact(&mut header)?;
        key.decrypt(&mut header);
        if header[11] != check {
            return Err(wrong());
        }
        Ok(key)
    }
    pub fn decrypt(&mut self, buf: &mut [u8]) {
        for b in buf {
            let t = (self.0[2] & 65535) | 2;
            *b ^= ((t * (t ^ 1)) >> 8) as u8;
            self.update(*b)
        }
    }
}
impl Drop for Legacy {
    fn drop(&mut self) {
        for k in &mut self.0 {
            unsafe { std::ptr::write_volatile(k, 0) }
        }
    }
}
