//! Everything that talks to Windows about files, without any UI.

pub mod data;
pub mod drag;
pub mod drives;
pub mod errors;
pub mod fmt;
pub mod fresh;
pub mod kind;
pub mod list;
pub mod lnk;
pub mod locks;
pub mod loose;
pub mod office;
pub mod png;
pub mod reg;
pub mod sort;
pub mod turn;
pub mod watch;
pub mod wide;

/// Bytes that only this process uses.
pub fn memory() -> u64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of_val(&m) as u32;
    let _ = unsafe { GetProcessMemoryInfo(windows::Win32::System::Threading::GetCurrentProcess(), &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size) };
    m.PrivateUsage as u64
}
