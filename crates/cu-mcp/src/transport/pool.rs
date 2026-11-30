//! A tiny elastic thread pool: reuses idle workers, spawns a new one when all are busy, so a long
//! `wait` never blocks a quick `click` queued behind it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

type Job = Box<dyn FnOnce() + Send + 'static>;

pub(crate) struct Pool {
    tx: Sender<Job>,
    rx: Arc<Mutex<Receiver<Job>>>,
    /// Workers blocked in `recv` that no queued job has claimed yet.
    idle: Arc<AtomicUsize>,
}

impl Pool {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx: Arc::new(Mutex::new(rx)), idle: Arc::new(AtomicUsize::new(0)) }
    }

    pub fn execute(&self, job: impl FnOnce() + Send + 'static) {
        // Claim an idle worker; every job sent through the channel has one waiting for it.
        // (`fetch_update` is deprecated in favour of `try_update` on newer toolchains, which the
        // MSRV does not have yet.)
        #[allow(deprecated)]
        let claimed =
            self.idle.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok();
        let mut job: Job = Box::new(job);
        if claimed {
            match self.tx.send(job) {
                Ok(()) => return,
                Err(e) => job = e.0,
            }
        }
        let (rx, idle) = (self.rx.clone(), self.idle.clone());
        let first = job;
        let spawned = std::thread::Builder::new().name("cu-mcp-worker".into()).spawn(move || {
            first();
            loop {
                idle.fetch_add(1, Ordering::AcqRel);
                let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                match next {
                    Ok(job) => job(),
                    Err(_) => break,
                }
            }
        });
        if let Err(e) = spawned {
            // Out of threads: there is no useful recovery, so make it visible.
            eprintln!("cu-mcp: failed to spawn worker thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn long_job_does_not_block_others() {
        let pool = Pool::new();
        let (tx, rx) = channel();
        let t1 = tx.clone();
        pool.execute(move || {
            std::thread::sleep(Duration::from_millis(300));
            t1.send("slow").unwrap();
        });
        std::thread::sleep(Duration::from_millis(20));
        let t2 = tx.clone();
        pool.execute(move || t2.send("fast").unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_millis(200)).unwrap(), "fast");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "slow");
        // The two workers are reused now.
        for _ in 0..10 {
            let t = tx.clone();
            pool.execute(move || t.send("again").unwrap());
            assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "again");
        }
    }
}
