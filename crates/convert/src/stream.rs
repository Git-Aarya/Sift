//! Files for the parts of Windows that only read and write streams.
//!
//! Windows makes streams of files itself, but those let go of their file later, on another thread.
//! When the file gets its final name in that very moment, the two can wait for each other forever.
//! Here a file is just a file, which is closed when the last one who needs it is done.

use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use windows::core::{implement, Error, Ref, Result, HRESULT};
use windows::Storage::Streams::IRandomAccessStream;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, S_FALSE, S_OK, STG_E_INVALIDFUNCTION};
use windows::Win32::System::Com::*;
use windows::Win32::System::WinRT::{CreateRandomAccessStreamOverStream, BSOS_DEFAULT};

/// Opens a file for reading, or makes a new one.
pub fn open(p: &Path, new: bool) -> Result<IRandomAccessStream> {
    let file = if new { File::options().read(true).write(true).create_new(true).open(p) } else { File::open(p) }?;
    let mode = if new { STGM_READWRITE } else { STGM_READ };
    let s: IStream = OnFile { file: Arc::new(file), at: Mutex::new(0), mode }.into();
    unsafe { CreateRandomAccessStreamOverStream(&s, BSOS_DEFAULT) }
}

#[implement(IStream)]
struct OnFile {
    file: Arc<File>,
    at: Mutex<u64>,
    mode: STGM,
}

impl OnFile {
    /// Reads or writes where the stream is, and goes on by as much.
    fn step(&self, done: *mut u32, f: impl FnOnce(&File, u64) -> std::io::Result<usize>) -> Result<u32> {
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let n = f(&self.file, *at)? as u32;
        *at += n as u64;
        if let Some(d) = unsafe { done.as_mut() } {
            *d = n;
        }
        Ok(n)
    }
}

impl ISequentialStream_Impl for OnFile_Impl {
    fn Read(&self, to: *mut core::ffi::c_void, most: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_INVALIDARG;
        }
        let to = unsafe { std::slice::from_raw_parts_mut(to.cast::<u8>(), most as usize) };
        let all = |file: &File, at: u64| {
            let mut n = 0;
            while n < to.len() {
                match file.seek_read(&mut to[n..], at + n as u64)? {
                    0 => break,
                    more => n += more,
                }
            }
            Ok(n)
        };
        match self.step(read, all) {
            Ok(n) if n < most => S_FALSE,
            Ok(_) => S_OK,
            Err(e) => e.code(),
        }
    }
    fn Write(&self, from: *const core::ffi::c_void, count: u32, written: *mut u32) -> HRESULT {
        if from.is_null() {
            return E_INVALIDARG;
        }
        let from = unsafe { std::slice::from_raw_parts(from.cast::<u8>(), count as usize) };
        let all = |file: &File, at: u64| {
            let mut n = 0;
            while n < from.len() {
                n += file.seek_write(&from[n..], at + n as u64)?;
            }
            Ok(n)
        };
        self.step(written, all).map_or_else(|e| e.code(), |_| S_OK)
    }
}

impl IStream_Impl for OnFile_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let mut at = self.at.lock().unwrap_or_else(PoisonError::into_inner);
        let base = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.file.metadata()?.len(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = base.checked_add_signed(by).ok_or(Error::from(STG_E_INVALIDFUNCTION))?;
        if let Some(n) = unsafe { now.as_mut() } {
            *n = *at;
        }
        Ok(())
    }
    fn SetSize(&self, size: u64) -> Result<()> {
        Ok(self.file.set_len(size)?)
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Stat(&self, to: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        let to = unsafe { to.as_mut() }.ok_or(Error::from(E_INVALIDARG))?;
        *to = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.file.metadata()?.len(), grfMode: self.mode, ..Default::default() };
        Ok(())
    }
    /// The same file, with a place in it of its own.
    fn Clone(&self) -> Result<IStream> {
        let at = *self.at.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(OnFile { file: self.file.clone(), at: Mutex::new(at), mode: self.mode }.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Storage::Streams::{DataReader, DataWriter, InputStreamOptions};

    #[test]
    fn a_file_is_a_stream() {
        super::super::runtime();
        let p = std::env::temp_dir().join(format!("sift-convert-stream-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let data: Vec<u8> = (0..100_000u32).flat_map(u32::to_le_bytes).collect();

        let s = open(&p, true).unwrap();
        assert!(s.CanWrite().unwrap() && s.CanRead().unwrap());
        let w = DataWriter::CreateDataWriter(&s).unwrap();
        w.WriteBytes(&data).unwrap();
        assert_eq!(w.StoreAsync().unwrap().join().unwrap() as usize, data.len());
        assert_eq!(s.Size().unwrap() as usize, data.len());
        s.SetSize(data.len() as u64 - 4).unwrap();
        // It can have its final name while others still hold it, and be deleted.
        let q = p.with_extension("done");
        let _ = std::fs::remove_file(&q);
        std::fs::rename(&p, &q).unwrap();
        assert!(open(&q, true).is_err(), "a new file never takes the place of another");
        drop((w, s));
        assert_eq!(std::fs::read(&q).unwrap(), data[..data.len() - 4]);

        let s = open(&q, false).unwrap();
        assert!(!s.CanWrite().unwrap());
        // Two that read at the same time don't disturb each other.
        let (a, b) = (s.CloneStream().unwrap(), s.GetInputStreamAt(4000).unwrap());
        let read = |r: DataReader, n: u32| {
            r.SetInputStreamOptions(InputStreamOptions::Partial).unwrap();
            let got = r.LoadAsync(n).unwrap().join().unwrap();
            let mut out = vec![0; got as usize];
            r.ReadBytes(&mut out).unwrap();
            out
        };
        let rb = DataReader::CreateDataReader(&b).unwrap();
        let ra = DataReader::CreateDataReader(&a).unwrap();
        assert_eq!(read(rb, 100), data[4000..4100]);
        assert_eq!(read(ra, 100), data[..100]);
        s.Seek(data.len() as u64 - 104).unwrap();
        assert_eq!(read(DataReader::CreateDataReader(&s).unwrap(), 500).len(), 100, "and the end is the end");
        std::fs::remove_file(&q).unwrap();
    }
}
