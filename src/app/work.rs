//! Work that must not hold up the window. A job runs on another thread and hands back a closure
//! that runs on the UI thread, so everything it does to the app is ordinary single-threaded code.

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::App;
use crate::sys::errors::careful;

pub type Then = Box<dyn FnOnce(&mut App) + Send>;
type Job = Box<dyn FnOnce() + Send>;

/// Sends closures to the UI thread and wakes it.
#[derive(Clone)]
pub struct Tx {
    tx: Sender<Then>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Tx {
    pub fn send(&self, f: impl FnOnce(&mut App) + Send + 'static) {
        if self.tx.send(Box::new(f)).is_ok() {
            (self.wake)();
        }
    }
    /// There is more to take in.
    pub fn wake(&self) {
        (self.wake)();
    }
}

/// Threads start when there is work and leave again when there isn't, so an idle app has none.
#[derive(Default)]
struct Pool {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    threads: usize,
    idle: usize,
}

const MOST_THREADS: usize = 6;
const LINGER: Duration = Duration::from_secs(8);

pub struct Work {
    pub tx: Tx,
    rx: Receiver<Then>,
    pool: Arc<Pool>,
}

impl Work {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = channel();
        Self { tx: Tx { tx, wake: Arc::new(wake) }, rx, pool: Arc::default() }
    }

    /// Runs `job` on a worker and then `then` on the UI thread with what it returned.
    pub fn run<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static, then: impl FnOnce(&mut App, T) + Send + 'static) {
        self.maybe(move || Some(job()), then);
    }

    /// The same for work that usually finds nothing, and then doesn't wake anybody.
    pub fn maybe<T: Send + 'static>(&self, job: impl FnOnce() -> Option<T> + Send + 'static, then: impl FnOnce(&mut App, T) + Send + 'static) {
        let tx = self.tx.clone();
        self.start(Box::new(move || match careful(job) {
            Some(Some(v)) => tx.send(move |app| then(app, v)),
            Some(None) => {}
            None => tx.send(App::tell_mistake),
        }));
    }

    fn start(&self, job: Job) {
        let mut s = self.pool.state.lock().unwrap();
        s.queue.push_back(job);
        if s.idle >= s.queue.len() || s.threads >= MOST_THREADS {
            self.pool.ready.notify_one();
            return;
        }
        s.threads += 1;
        let pool = self.pool.clone();
        spawn("worker", move || pool.serve());
    }

    /// Runs something that may block for long, such as a network call, on a thread of its own, so
    /// it can't use up the pool.
    pub fn slow(&self, job: impl FnOnce(Tx) + Send + 'static) {
        let tx = self.tx.clone();
        spawn("slow", move || {
            if careful(|| job(tx.clone())).is_none() {
                tx.send(App::tell_mistake);
            }
        });
    }

    pub fn next(&self) -> Option<Then> {
        self.rx.try_recv().ok()
    }
    /// Whether the pool is still working on something.
    #[cfg(test)]
    pub fn is_busy(&self) -> bool {
        let s = self.pool.state.lock().unwrap();
        !s.queue.is_empty() || s.threads > s.idle
    }
    /// Waits for something to finish. Only for running without a window.
    pub fn wait(&self, most: Duration) -> Option<Then> {
        self.rx.recv_timeout(most).ok()
    }
}

/// Small stacks: this work isn't deeply nested, and every thread costs memory.
pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).stack_size(512 * 1024).spawn(f);
}

impl Pool {
    fn serve(&self) {
        let mut s = self.state.lock().unwrap();
        loop {
            if let Some(job) = s.queue.pop_front() {
                drop(s);
                job();
                s = self.state.lock().unwrap();
                continue;
            }
            s.idle += 1;
            let (back, waited) = self.ready.wait_timeout(s, LINGER).unwrap();
            s = back;
            s.idle -= 1;
            if waited.timed_out() && s.queue.is_empty() {
                s.threads -= 1;
                return;
            }
        }
    }
}
