use super::*;
use std::{
    collections::{HashMap, HashSet},
    io,
    net::{Shutdown, TcpListener, TcpStream},
    os::windows::io::AsRawSocket,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::Instant,
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_FAILED},
    Networking::WinSock::*,
    Security::Cryptography::*,
};

pub(crate) fn random() -> io::Result<String> {
    let mut buf = [0; 16];
    unsafe {
        BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()?;
    }
    Ok(u128::from_le_bytes(buf)
        .to_be_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

struct Live {
    sockets: HashMap<usize, Arc<TcpStream>>,
    seen: HashSet<Ipv4Addr>,
    busy: usize,
    idle: Instant,
    stopped: bool,
}

pub(crate) struct State {
    pub offer: Offer,
    pub host: String,
    pub token: String,
    pub tell: Box<dyn Fn(Event) + Send + Sync>,
    event: WSAEVENT,
    live: Mutex<Live>,
}

impl Server {
    /// Starts listening on one address of this PC. Events can arrive from different threads.
    pub fn start(
        offer: Offer,
        on: Ipv4Addr,
        tell: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Server, String> {
        if on.is_unspecified() || on.is_multicast() || on.is_broadcast() {
            return Err("Choose one network address.".into());
        }
        Self::bind(offer, on, Box::new(tell)).map_err(|e| e.to_string())
    }
    fn bind(
        offer: Offer,
        on: Ipv4Addr,
        tell: Box<dyn Fn(Event) + Send + Sync>,
    ) -> io::Result<Server> {
        let listener = TcpListener::bind((on, 0))?;
        let host = listener.local_addr()?.to_string();
        let token = random()?;
        let url = format!("http://{host}/{token}/");
        let event = unsafe { WSACreateEvent()? };
        let state = Arc::new(State {
            offer,
            host,
            token,
            tell,
            event,
            live: Mutex::new(Live {
                sockets: HashMap::new(),
                seen: HashSet::new(),
                busy: 0,
                idle: Instant::now(),
                stopped: false,
            }),
        });
        if unsafe {
            WSAEventSelect(
                SOCKET(listener.as_raw_socket() as usize),
                Some(event),
                FD_ACCEPT as i32,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let copy = state.clone();
        thread::Builder::new().spawn(move || copy.listen(listener))?;
        Ok(Server { url, state })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.stop();
    }
}
impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            let _ = WSACloseEvent(self.event);
        }
    }
}

pub(crate) struct Active<'a>(&'a State);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut live = self.0.live();
        live.busy -= 1;
        live.idle = Instant::now();
        if live.busy == 0 {
            self.0.wake();
        }
    }
}

impl State {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wake(&self) {
        unsafe {
            let _ = WSASetEvent(self.event);
        }
    }
    pub fn stopped(&self) -> bool {
        self.live().stopped
    }
    fn stop(&self) {
        let mut live = self.live();
        live.stopped = true;
        for stream in live.sockets.values() {
            let _ = stream.shutdown(Shutdown::Both);
            // Shutdown alone can leave a receive already in progress waiting on Windows.
            unsafe {
                let _ = windows::Win32::System::IO::CancelIoEx(
                    HANDLE(stream.as_raw_socket() as _),
                    None,
                );
            }
        }
        self.wake();
    }
    pub fn begin(&self, ip: Ipv4Addr, ua: &str) -> Option<Active<'_>> {
        let mut live = self.live();
        if live.stopped {
            return None;
        }
        live.busy += 1;
        let first = live.seen.len() < 4096 && live.seen.insert(ip);
        drop(live);
        let guard = Active(self);
        if first {
            let device = if ua.contains("iPhone") {
                "iPhone".into()
            } else if ua.contains("iPad") {
                "iPad".into()
            } else if ua.contains("Android") {
                "Android phone".into()
            } else if ua.contains("Windows") {
                "Windows PC".into()
            } else if ua.contains("Macintosh") {
                // An iPad says that too.
                "Mac or iPad".into()
            } else {
                ip.to_string()
            };
            (self.tell)(Event::Opened { device });
        }
        Some(guard)
    }
    // A single event wakes the accept loop on connection, last transfer ending or shutdown.
    fn listen(self: Arc<Self>, listener: TcpListener) {
        let mut expired = false;
        loop {
            let timeout = {
                let mut live = self.live();
                if live.stopped {
                    break;
                }
                if live.busy != 0 {
                    u32::MAX
                } else {
                    let left = self.offer.expires.saturating_sub(live.idle.elapsed());
                    if left.is_zero() {
                        live.stopped = true;
                        expired = true;
                        break;
                    }
                    left.as_millis().clamp(1, u32::MAX as u128 - 1) as u32
                }
            };
            unsafe {
                if WSAWaitForMultipleEvents(&[HANDLE(self.event.0 as _)], false, timeout, false)
                    == WAIT_FAILED
                {
                    break;
                }
                if WSAEnumNetworkEvents(
                    SOCKET(listener.as_raw_socket() as usize),
                    self.event,
                    &mut WSANETWORKEVENTS::default(),
                ) != 0
                {
                    break;
                }
            }
            if self.stopped() {
                break;
            }
            if let Ok((stream, addr)) = listener.accept() {
                if let std::net::IpAddr::V4(ip) = addr.ip() {
                    let _ = self.accept(stream, ip);
                }
            }
        }
        drop(listener);
        self.stop();
        if expired {
            (self.tell)(Event::Expired)
        }
    }
    fn accept(self: &Arc<Self>, stream: TcpStream, ip: Ipv4Addr) -> io::Result<()> {
        let key = stream.as_raw_socket() as usize;
        // On Windows accepted sockets inherit the listener's event registration.
        if unsafe { WSAEventSelect(SOCKET(key), None, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut live = self.live();
        if live.stopped {
            return Ok(());
        }
        if live.sockets.len() >= 16 {
            drop(live);
            return http::error(&stream, 503);
        }
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(Duration::from_secs(20)))?;
        let stream = Arc::new(stream);
        live.sockets.insert(key, stream.clone());
        drop(live);
        let guard = Connection(self.clone(), key);
        thread::Builder::new().spawn(move || {
            let _ = http::serve(&guard.0, &stream, ip);
            drop(guard);
        })?;
        Ok(())
    }
}

struct Connection(Arc<State>, usize);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.live().sockets.remove(&self.1);
    }
}
