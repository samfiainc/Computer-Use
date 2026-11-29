//! Process-wide window-list cache.
//!
//! A `CGWindowListCopyWindowInfo` round trip to the window server costs ~1 ms for the on-screen
//! list. Within one agent step the same list is usually asked for several times (find a
//! window, hit-test, check occlusion), so the parsed list is kept for a short TTL chosen by the
//! caller and dropped early whenever anything signals a change (workspace notifications, the
//! monitor thread's poll, process exits, or an explicit [`invalidate`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cu_core::{Pid, Result};

use super::{cg, registry::Registry};
use crate::window::WindowDetails;

struct Cached {
    at: Instant,
    epoch: u64,
    list: Arc<Vec<WindowDetails>>,
}

static EPOCH: AtomicU64 = AtomicU64::new(0);
static CACHE: Mutex<[Option<Cached>; 4]> = Mutex::new([None, None, None, None]);
static REFRESH: Mutex<()> = Mutex::new(());

fn slot(on_screen_only: bool, exclude_desktop: bool) -> usize {
    usize::from(on_screen_only) * 2 + usize::from(exclude_desktop)
}

/// Drop every cached list (cheap: one atomic increment).
pub fn invalidate() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn fresh(slot: usize, max_age: Duration) -> Option<Arc<Vec<WindowDetails>>> {
    if max_age.is_zero() {
        return None;
    }
    let cache = CACHE.lock().ok()?;
    let c = cache[slot].as_ref()?;
    (c.epoch == EPOCH.load(Ordering::Acquire) && c.at.elapsed() <= max_age).then(|| c.list.clone())
}

/// The window list for these OS-side options, from cache if younger than `max_age` and not
/// invalidated since. Concurrent misses are coalesced into one OS query.
pub fn get(
    on_screen_only: bool,
    exclude_desktop: bool,
    max_age: Duration,
) -> Result<Arc<Vec<WindowDetails>>> {
    let s = slot(on_screen_only, exclude_desktop);
    if let Some(list) = fresh(s, max_age) {
        return Ok(list);
    }
    let _one_at_a_time = REFRESH.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(list) = fresh(s, max_age) {
        return Ok(list);
    }
    refresh_locked(on_screen_only, exclude_desktop)
}

/// Query the OS now and replace the cached list.
pub fn refresh(on_screen_only: bool, exclude_desktop: bool) -> Result<Arc<Vec<WindowDetails>>> {
    let _one_at_a_time = REFRESH.lock().unwrap_or_else(|p| p.into_inner());
    refresh_locked(on_screen_only, exclude_desktop)
}

fn refresh_locked(on_screen_only: bool, exclude_desktop: bool) -> Result<Arc<Vec<WindowDetails>>> {
    let epoch = EPOCH.load(Ordering::Acquire);
    let mut list = cg::details(on_screen_only, exclude_desktop)?;
    fill_bundle_ids(&mut list);
    if !on_screen_only {
        crate::spaces::fill_active_space(&mut list);
    }
    let list = Arc::new(list);
    if let Ok(mut c) = CACHE.lock() {
        c[slot(on_screen_only, exclude_desktop)] =
            Some(Cached { at: Instant::now(), epoch, list: list.clone() });
    }
    Ok(list)
}

/// pid -> (owner name, bundle id). The owner name guards against pid reuse.
type BundleCache = Mutex<HashMap<Pid, (String, Option<String>)>>;

fn bundle_cache() -> &'static BundleCache {
    static C: OnceLock<BundleCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fill_bundle_ids(list: &mut [WindowDetails]) {
    let Ok(mut cache) = bundle_cache().lock() else { return };
    if cache.len() > 1024 {
        cache.clear();
    }
    for w in list.iter_mut() {
        let pid = w.info.pid;
        if let Some((owner, id)) = cache.get(&pid) {
            if *owner == w.info.app_name {
                w.bundle_id = id.clone();
                continue;
            }
        }
        let id = objc2::rc::autoreleasepool(|_| {
            Registry::get()
                .app(pid)
                .or_else(|| objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid))
                .and_then(|a| a.bundleIdentifier())
                .map(|b| b.to_string())
        });
        cache.insert(pid, (w.info.app_name.clone(), id.clone()));
        w.bundle_id = id;
    }
}
