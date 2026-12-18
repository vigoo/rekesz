use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::rendering::{SourceIdentity, cancelled_image_error, decoded::DecodedSource};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct DecodedSourceKey {
    path: PathBuf,
    identity: SourceIdentity,
}

impl DecodedSourceKey {
    pub(crate) fn new(path: PathBuf, identity: SourceIdentity) -> Self {
        Self { path, identity }
    }
}

enum DecodedSourceEntry {
    Loading,
    Ready(Arc<DecodedSource>),
}

struct DecodedSourceState {
    entries: HashMap<DecodedSourceKey, DecodedSourceEntry>,
    order: VecDeque<DecodedSourceKey>,
    capacity: usize,
}

impl DecodedSourceState {
    fn touch(&mut self, key: DecodedSourceKey) {
        self.order.retain(|candidate| candidate != &key);
        self.order.push_back(key);
    }

    fn evict_excess(&mut self, protect: Option<&DecodedSourceKey>) {
        while self.order.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if protect != Some(&oldest) {
                self.entries.remove(&oldest);
            }
        }
    }
}

/// RAW-only reuse of decoded linear sources. Callers consult the render plan
/// before entering this cache, keeping variant-sensitive standard decodes out.
pub(crate) struct DecodedSourceCache {
    state: Mutex<DecodedSourceState>,
    wake: Condvar,
    hits: AtomicU64,
}

impl DecodedSourceCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(DecodedSourceState {
                entries: HashMap::new(),
                order: VecDeque::new(),
                capacity: capacity.max(1),
            }),
            wake: Condvar::new(),
            hits: AtomicU64::new(0),
        }
    }

    pub(crate) fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub(crate) fn set_capacity(&self, capacity: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.capacity = capacity.max(1);
        state.evict_excess(None);
    }

    /// Returns a ready cached decoded source if present, or waits if another
    /// render is currently `Loading` the exact same key (coalescing duplicate
    /// RAW decodes without inserting a new entry on a cold miss).
    pub(crate) fn get_or_wait_ready(
        &self,
        key: &DecodedSourceKey,
        cancelled: &AtomicBool,
    ) -> image::ImageResult<Option<Arc<DecodedSource>>> {
        loop {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.entries.get(key) {
                Some(DecodedSourceEntry::Ready(source)) => {
                    let source = source.clone();
                    state.touch(key.clone());
                    drop(state);
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(Some(source));
                }
                Some(DecodedSourceEntry::Loading) => {
                    if cancelled.load(Ordering::Acquire) {
                        return Err(cancelled_image_error());
                    }
                    drop(
                        self.wake
                            .wait_timeout(state, std::time::Duration::from_millis(20))
                            .unwrap_or_else(|poisoned| poisoned.into_inner()),
                    );
                }
                None => return Ok(None),
            }
        }
    }

    /// Inserts a freshly decoded source if no entry exists for `key` (used when
    /// a speculative thumbnail was promoted to foreground while decoding).
    pub(crate) fn insert_ready(&self, key: DecodedSourceKey, source: Arc<DecodedSource>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.entries.contains_key(&key) {
            state
                .entries
                .insert(key.clone(), DecodedSourceEntry::Ready(source));
            state.touch(key.clone());
            state.evict_excess(Some(&key));
            drop(state);
            self.wake.notify_all();
        }
    }

    pub(crate) fn get_or_decode(
        &self,
        key: DecodedSourceKey,
        cancelled: &AtomicBool,
        decode: impl FnOnce() -> image::ImageResult<Arc<DecodedSource>>,
    ) -> image::ImageResult<Arc<DecodedSource>> {
        let mut decode = Some(decode);
        loop {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.entries.get(&key) {
                Some(DecodedSourceEntry::Ready(source)) => {
                    let source = source.clone();
                    state.touch(key);
                    drop(state);
                    self.hits.fetch_add(1, Ordering::Relaxed);
                    return Ok(source);
                }
                Some(DecodedSourceEntry::Loading) => {
                    if cancelled.load(Ordering::Acquire) {
                        return Err(cancelled_image_error());
                    }
                    drop(
                        self.wake
                            .wait_timeout(state, std::time::Duration::from_millis(20))
                            .unwrap_or_else(|poisoned| poisoned.into_inner()),
                    );
                }
                None => {
                    state
                        .entries
                        .insert(key.clone(), DecodedSourceEntry::Loading);
                    drop(state);
                    let mut guard = LoadingGuard {
                        cache: self,
                        key: Some(key.clone()),
                    };
                    let result = decode.take().expect("decode closure used once")();
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match &result {
                        Ok(source) => {
                            state
                                .entries
                                .insert(key.clone(), DecodedSourceEntry::Ready(source.clone()));
                            state.touch(key.clone());
                            state.evict_excess(Some(&key));
                        }
                        Err(_) => {
                            state.entries.remove(&key);
                        }
                    }
                    guard.disarm();
                    drop(state);
                    self.wake.notify_all();
                    return result;
                }
            }
        }
    }
}

/// Ensures an unwinding panic inside the decode closure removes the `Loading`
/// sentinel and wakes waiting threads instead of wedging them forever.
struct LoadingGuard<'a> {
    cache: &'a DecodedSourceCache,
    key: Option<DecodedSourceKey>,
}

impl LoadingGuard<'_> {
    fn disarm(&mut self) {
        self.key = None;
    }
}

impl Drop for LoadingGuard<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut state = self
                .cache
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(state.entries.get(&key), Some(DecodedSourceEntry::Loading)) {
                state.entries.remove(&key);
            }
            drop(state);
            self.cache.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests;
