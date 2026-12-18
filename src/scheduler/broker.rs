//! Unified priority ladder and typed resource permit broker.
//!
//! All CPU, RAW decode, and disk I/O concurrency gates share a single
//! [`ResourceBroker`] ordered by [`TaskPriority`], replacing the previously
//! overlapping `JobLimiter`, `RenderPipeline::PermitPool`, and
//! `DirectoryScanner` pools.

use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use super::{
    MaintenanceAdmission, PriorityClass,
    maintenance::AdmissionNotifier,
    tracker::{TaskGuard, TaskRegistry, TrackedTaskKind, TrackedTaskSnapshot, TrackedTaskStatus},
};

const MAX_COMPUTE_POOL_THREADS: usize = crate::config::MAX_JOB_PARALLELISM;
static COMPUTE_POOL_THREADS: AtomicUsize = AtomicUsize::new(0);
static COMPUTE_POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();

/// Records a startup thread-count floor for [`shared_compute_pool`] before it
/// is first initialized. Returns `true` if accepted before pool creation, or
/// `false` if the singleton pool was already initialized. The pool always
/// allocates at least `available_parallelism()` threads (bounded to `2..=64`)
/// so live `job_parallelism` increases can utilize all host cores without
/// restarting.
pub fn configure_shared_compute_pool(threads: usize) -> bool {
    if COMPUTE_POOL.get().is_some() {
        return false;
    }
    COMPUTE_POOL_THREADS.store(
        threads.clamp(1, MAX_COMPUTE_POOL_THREADS),
        Ordering::Release,
    );
    true
}

/// Shared bounded Rayon compute pool for pure CPU compute work (RAW decode &
/// linear transform and recognition HNSW index builds).
///
/// Work running inside this pool must acquire any [`ResourceBroker`] permits
/// *before* entering `install(...)` so compute threads never park waiting on
/// each other.
pub fn shared_compute_pool() -> &'static rayon::ThreadPool {
    COMPUTE_POOL.get_or_init(|| {
        let host = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(2);
        let configured = COMPUTE_POOL_THREADS.load(Ordering::Acquire);
        // Size the process-wide compute pool to at least the host's logical
        // CPU count (or an explicit higher startup setting) so raising
        // `job_parallelism` live in Settings immediately utilizes all cores
        // without restarting. Concurrency stays strictly bounded by
        // `ResourceBroker`.
        let threads = host.max(configured).clamp(2, MAX_COMPUTE_POOL_THREADS);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("rekesz-compute-{index}"))
            .build()
            .expect("failed to start shared compute pool")
    })
}

/// How long a non-interactive waiter waits before it is allowed to claim freed
/// capacity (including the foreground reserve) ahead of fresher arrivals.
/// Higher tiers still win every fresh admission; the grace only prevents
/// indefinite starvation of background work under sustained foreground traffic.
pub(crate) const BACKGROUND_GRACE: Duration = Duration::from_secs(2);

/// Unified 6-tier priority ladder shared across schedulers and resource pools.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum TaskPriority {
    /// Background maintenance (face analysis, recognition refresh, summary
    /// rebuild, library inventory scan).
    #[default]
    Maintenance = 0,
    /// Speculative prefetch (idle grid/import prefetch, background tree
    /// expansion, adjacent-photo speculative decode).
    Speculative = 1,
    /// Near-viewport overscan rows and selected-folder background metadata.
    NearViewport = 2,
    /// User-initiated batch operations (export, import copy/stage/hash,
    /// Lightroom import).
    UserBatch = 3,
    /// On-screen content currently visible to the user (grid/people/import
    /// thumbnails, triage filmstrip, map tiles/render).
    Visible = 4,
    /// Direct user interaction waiting for immediate feedback (active image,
    /// triage focus, selected folder listing, recursive grid listing, album
    /// move/rename, interactive DB queries).
    Interactive = 5,
}

impl TaskPriority {
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Maintenance,
            1 => Self::Speculative,
            2 => Self::NearViewport,
            3 => Self::UserBatch,
            4 => Self::Visible,
            _ => Self::Interactive,
        }
    }

    pub const fn is_foreground(self) -> bool {
        matches!(self, Self::Visible | Self::Interactive)
    }

    pub const fn from_interactive(interactive: bool) -> Self {
        if interactive {
            Self::Interactive
        } else {
            Self::Maintenance
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Interactive => "Interactive",
            Self::Visible => "Visible",
            Self::UserBatch => "User batch",
            Self::NearViewport => "Near viewport",
            Self::Speculative => "Speculative",
            Self::Maintenance => "Maintenance",
        }
    }
}

impl From<PriorityClass> for TaskPriority {
    fn from(class: PriorityClass) -> Self {
        match class {
            PriorityClass::Interactive => Self::Interactive,
            PriorityClass::Visible => Self::Visible,
            PriorityClass::NearViewport => Self::NearViewport,
            PriorityClass::Speculative => Self::Speculative,
        }
    }
}

/// Lock-free monotonic priority cell allowing a queued waiter (for example a
/// background directory scan whose folder was just selected) to be promoted
/// without holding any pool lock.
#[derive(Clone, Debug)]
pub struct PromotionCell(Arc<AtomicU8>);

impl PromotionCell {
    pub fn new(priority: TaskPriority) -> Self {
        Self(Arc::new(AtomicU8::new(priority as u8)))
    }

    pub fn get(&self) -> TaskPriority {
        TaskPriority::from_u8(self.0.load(Ordering::Acquire))
    }

    /// Monotonically raises the priority to at least `priority`. Returns `true`
    /// if the stored priority actually increased.
    pub fn promote(&self, priority: TaskPriority) -> bool {
        let target = priority as u8;
        let previous = self.0.fetch_max(target, Ordering::AcqRel);
        target > previous
    }
}

/// Typed resource pools owned by [`ResourceBroker`].
///
/// Lock/acquisition ordering invariant when a single thread holds multiple
/// permits simultaneously: always acquire [`ResourceKind::Cpu`] before
/// [`ResourceKind::RawDecode`], and never nest two acquisitions of the same
/// [`ResourceKind`] on the same thread.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ResourceKind {
    Cpu,
    RawDecode,
    DiskIo,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PoolSnapshot {
    pub capacity: usize,
    pub active: usize,
    pub waiters: usize,
    pub foreground_active: usize,
    pub foreground_waiters: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BrokerSnapshot {
    pub cpu: PoolSnapshot,
    pub raw_decode: PoolSnapshot,
    pub disk_io: PoolSnapshot,
}

/// Tracks active and waiting foreground (`Visible` / `Interactive`) permits
/// across all three resource pools so a bound [`MaintenanceAdmission`] pauses
/// background maintenance automatically whenever foreground work is in flight,
/// and non-foreground broker waiters yield while an `Interactive` task is active.
struct ForegroundTracker {
    count: Arc<AtomicUsize>,
    interactive_count: AtomicUsize,
    notifier: Mutex<Option<AdmissionNotifier>>,
    pools: OnceLock<[Weak<ResourcePool>; 3]>,
}

impl ForegroundTracker {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            count: Arc::new(AtomicUsize::new(0)),
            interactive_count: AtomicUsize::new(0),
            notifier: Mutex::new(None),
            pools: OnceLock::new(),
        })
    }

    fn attach_pools(
        &self,
        cpu: &Arc<ResourcePool>,
        raw_decode: &Arc<ResourcePool>,
        disk_io: &Arc<ResourcePool>,
    ) {
        let _ = self.pools.set([
            Arc::downgrade(cpu),
            Arc::downgrade(raw_decode),
            Arc::downgrade(disk_io),
        ]);
    }

    fn has_interactive(&self) -> bool {
        self.interactive_count.load(Ordering::Acquire) > 0
    }

    fn enter(self: &Arc<Self>, priority: TaskPriority) -> ForegroundSlotGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        let interactive = priority == TaskPriority::Interactive;
        if interactive {
            self.interactive_count.fetch_add(1, Ordering::AcqRel);
        }
        ForegroundSlotGuard {
            tracker: Arc::clone(self),
            interactive,
        }
    }

    fn leave(&self, was_interactive: bool) {
        if self.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            let notifier = self
                .notifier
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(notifier) = notifier.as_ref() {
                notifier.notify();
            }
        }
        if was_interactive
            && self.interactive_count.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(pools) = self.pools.get()
        {
            for pool in pools.iter().filter_map(Weak::upgrade) {
                let _state = pool
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                drop(_state);
                pool.wake.notify_all();
            }
        }
    }

    fn bind(&self, admission: &MaintenanceAdmission) {
        {
            let mut slot = self
                .notifier
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(admission.notifier());
        }
        admission.set_broker_foreground_counter(Arc::clone(&self.count));
    }
}

struct ForegroundSlotGuard {
    tracker: Arc<ForegroundTracker>,
    interactive: bool,
}

impl ForegroundSlotGuard {
    fn promote_to_interactive(&mut self) {
        if !self.interactive {
            self.interactive = true;
            self.tracker
                .interactive_count
                .fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl Drop for ForegroundSlotGuard {
    fn drop(&mut self) {
        self.tracker.leave(self.interactive);
    }
}

/// Shared priority-aware concurrency broker for CPU, RAW decode, and disk I/O.
#[derive(Clone)]
pub struct ResourceBroker {
    cpu: Arc<ResourcePool>,
    raw_decode: Arc<ResourcePool>,
    disk_io: Arc<ResourcePool>,
    foreground: Arc<ForegroundTracker>,
    tasks: Arc<TaskRegistry>,
}

pub struct ResourcePermit {
    pool: Arc<ResourcePool>,
    units: usize,
    foreground: bool,
    foreground_guard: Option<ForegroundSlotGuard>,
}

impl Drop for ResourcePermit {
    fn drop(&mut self) {
        let mut state = self
            .pool
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(self.units);
        state.available = state.capacity.saturating_sub(state.active);
        if self.foreground {
            state.foreground_active = state.foreground_active.saturating_sub(1);
        }
        drop(state);
        self.pool.wake.notify_all();
        // Drop the foreground tracker guard AFTER releasing `pool.state` so
        // notifying `MaintenanceAdmission` never nests pool and admission locks.
        drop(self.foreground_guard.take());
    }
}

struct ResourcePool {
    name: &'static str,
    state: Mutex<PoolState>,
    wake: Condvar,
    background_grace: Duration,
    foreground: Arc<ForegroundTracker>,
}

struct PoolState {
    capacity: usize,
    foreground_reserve: usize,
    available: usize,
    active: usize,
    foreground_active: usize,
    next_ticket: u64,
    waiters: HashMap<u64, Waiter>,
}

enum WaiterPriority {
    Fixed(TaskPriority),
    Promotable(PromotionCell),
}

impl WaiterPriority {
    fn current(&self) -> TaskPriority {
        match self {
            Self::Fixed(priority) => *priority,
            Self::Promotable(cell) => cell.get(),
        }
    }
}

struct Waiter {
    priority: WaiterPriority,
    units: usize,
    enqueued: Instant,
    foreground_guard: Option<ForegroundSlotGuard>,
}

impl ResourceBroker {
    /// Creates a broker with explicit capacities for each resource pool.
    /// Pools with capacity > 1 keep 1 slot reserved for foreground
    /// ([`TaskPriority::Visible`] / [`TaskPriority::Interactive`]) work.
    pub fn new(cpu: usize, raw_decode: usize, disk_io: usize) -> Self {
        let cpu = cpu.max(1);
        let raw_decode = raw_decode.max(1);
        let disk_io = disk_io.max(1);
        let foreground = ForegroundTracker::new();
        let cpu = Arc::new(ResourcePool::new(
            "cpu",
            cpu,
            usize::from(cpu > 1),
            BACKGROUND_GRACE,
            Arc::clone(&foreground),
        ));
        let raw_decode = Arc::new(ResourcePool::new(
            "raw-decode",
            raw_decode,
            usize::from(raw_decode > 1),
            BACKGROUND_GRACE,
            Arc::clone(&foreground),
        ));
        let disk_io = Arc::new(ResourcePool::new(
            "disk-io",
            disk_io,
            usize::from(disk_io > 1),
            BACKGROUND_GRACE,
            Arc::clone(&foreground),
        ));
        foreground.attach_pools(&cpu, &raw_decode, &disk_io);
        Self {
            cpu,
            raw_decode,
            disk_io,
            foreground,
            tasks: Arc::new(TaskRegistry::default()),
        }
    }

    /// Derives default pool capacities from application settings. Keeps at
    /// least 2 `DiskIo` slots (1 foreground reserve + 1 background) even on
    /// single-worker configurations so foreground directory/cache reads stay
    /// responsive during background scans.
    pub fn for_parallelism(job_parallelism: usize, raw_parallelism: usize) -> Self {
        let cpu = job_parallelism.clamp(1, crate::config::MAX_JOB_PARALLELISM);
        let raw_decode = raw_parallelism.clamp(1, cpu);
        let disk_io = (cpu + 1).clamp(2, 6);
        Self::new(cpu, raw_decode, disk_io)
    }

    /// Live-updates CPU, RAW decode, and Disk I/O permit capacities for all
    /// subsystems sharing this broker without restarting or interrupting
    /// in-flight permits.
    pub fn reconfigure_parallelism(&self, job_parallelism: usize, raw_parallelism: usize) {
        let cpu = job_parallelism.clamp(1, crate::config::MAX_JOB_PARALLELISM);
        let raw_decode = raw_parallelism.clamp(1, cpu);
        let disk_io = (cpu + 1).clamp(2, 6);
        self.cpu.set_capacity(cpu, usize::from(cpu > 1));
        self.raw_decode
            .set_capacity(raw_decode, usize::from(raw_decode > 1));
        self.disk_io.set_capacity(disk_io, usize::from(disk_io > 1));
    }

    #[cfg(test)]
    pub(crate) fn with_pool_config(
        cpu: (usize, usize),
        raw_decode: (usize, usize),
        disk_io: (usize, usize),
        background_grace: Duration,
    ) -> Self {
        let foreground = ForegroundTracker::new();
        let cpu = Arc::new(ResourcePool::new(
            "cpu",
            cpu.0.max(1),
            cpu.1,
            background_grace,
            Arc::clone(&foreground),
        ));
        let raw_decode = Arc::new(ResourcePool::new(
            "raw-decode",
            raw_decode.0.max(1),
            raw_decode.1,
            background_grace,
            Arc::clone(&foreground),
        ));
        let disk_io = Arc::new(ResourcePool::new(
            "disk-io",
            disk_io.0.max(1),
            disk_io.1,
            background_grace,
            Arc::clone(&foreground),
        ));
        foreground.attach_pools(&cpu, &raw_decode, &disk_io);
        Self {
            cpu,
            raw_decode,
            disk_io,
            foreground,
            tasks: Arc::new(TaskRegistry::default()),
        }
    }

    /// Connects a [`MaintenanceAdmission`] gate to this broker so any active or
    /// waiting foreground (`Visible` / `Interactive`) resource permit
    /// automatically pauses background maintenance.
    pub fn bind_maintenance_admission(&self, admission: &MaintenanceAdmission) {
        self.foreground.bind(admission);
    }

    fn pool(&self, kind: ResourceKind) -> &Arc<ResourcePool> {
        match kind {
            ResourceKind::Cpu => &self.cpu,
            ResourceKind::RawDecode => &self.raw_decode,
            ResourceKind::DiskIo => &self.disk_io,
        }
    }

    pub fn acquire(
        &self,
        kind: ResourceKind,
        priority: TaskPriority,
        cancelled: &AtomicBool,
    ) -> Option<ResourcePermit> {
        self.acquire_units(kind, 1, priority, cancelled)
    }

    pub fn acquire_units(
        &self,
        kind: ResourceKind,
        units: usize,
        priority: TaskPriority,
        cancelled: &AtomicBool,
    ) -> Option<ResourcePermit> {
        let pool = self.pool(kind);
        pool.acquire(units, WaiterPriority::Fixed(priority), cancelled)
            .map(|(permit, _)| permit)
    }

    /// Acquires one unit from `kind` whose priority may be raised while queued
    /// through `priority`. Returns the permit together with the effective
    /// [`TaskPriority`] at the moment of admission.
    pub fn acquire_promotable(
        &self,
        kind: ResourceKind,
        priority: PromotionCell,
        cancelled: &AtomicBool,
    ) -> Option<(ResourcePermit, TaskPriority)> {
        let pool = self.pool(kind);
        pool.acquire(1, WaiterPriority::Promotable(priority), cancelled)
    }

    /// Wakes waiters on `kind` after an out-of-band priority promotion via
    /// [`PromotionCell::promote`]. Synchronously marks newly-foreground waiters
    /// on the [`ForegroundTracker`] so any bound [`MaintenanceAdmission`] sees
    /// `foreground_blocked == true` immediately, before the waiter thread wakes.
    pub fn notify_pool(&self, kind: ResourceKind) {
        let pool = self.pool(kind);
        let mut state = pool
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for waiter in state.waiters.values_mut() {
            let current = waiter.priority.current();
            if current.is_foreground() {
                match &mut waiter.foreground_guard {
                    Some(guard) if current == TaskPriority::Interactive => {
                        guard.promote_to_interactive();
                    }
                    Some(_) => {}
                    None => {
                        waiter.foreground_guard = Some(pool.foreground.enter(current));
                    }
                }
            }
        }
        drop(state);
        pool.wake.notify_all();
    }

    pub fn snapshot(&self) -> BrokerSnapshot {
        BrokerSnapshot {
            cpu: self.cpu.snapshot(),
            raw_decode: self.raw_decode.snapshot(),
            disk_io: self.disk_io.snapshot(),
        }
    }

    pub fn has_foreground_activity(&self) -> bool {
        let snapshot = self.snapshot();
        [snapshot.cpu, snapshot.raw_decode, snapshot.disk_io]
            .into_iter()
            .any(|pool| pool.foreground_active > 0 || pool.foreground_waiters > 0)
    }

    /// Registers a background task in the Activity drawer until the returned
    /// [`TaskGuard`] is dropped.
    pub fn track_task(
        &self,
        kind: TrackedTaskKind,
        label: impl Into<Arc<str>>,
        priority: TaskPriority,
        status: TrackedTaskStatus,
        cancel: Option<Arc<AtomicBool>>,
    ) -> TaskGuard {
        self.tasks.track(kind, label, priority, status, cancel)
    }

    pub fn tracked_tasks(&self) -> Vec<TrackedTaskSnapshot> {
        self.tasks.snapshot()
    }

    pub fn cancel_tracked_task(&self, id: u64) -> bool {
        let cancelled = self.tasks.cancel(id);
        if cancelled {
            self.notify_pool(ResourceKind::Cpu);
            self.notify_pool(ResourceKind::RawDecode);
            self.notify_pool(ResourceKind::DiskIo);
        }
        cancelled
    }
}

impl ResourcePool {
    fn new(
        name: &'static str,
        capacity: usize,
        foreground_reserve: usize,
        background_grace: Duration,
        foreground: Arc<ForegroundTracker>,
    ) -> Self {
        let capacity = capacity.max(1);
        Self {
            name,
            state: Mutex::new(PoolState {
                capacity,
                foreground_reserve: foreground_reserve.min(capacity.saturating_sub(1)),
                available: capacity,
                active: 0,
                foreground_active: 0,
                next_ticket: 0,
                waiters: HashMap::new(),
            }),
            wake: Condvar::new(),
            background_grace,
            foreground,
        }
    }

    fn set_capacity(&self, capacity: usize, foreground_reserve: usize) {
        let capacity = capacity.max(1);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.capacity = capacity;
        state.foreground_reserve = foreground_reserve.min(capacity.saturating_sub(1));
        state.available = capacity.saturating_sub(state.active);
        drop(state);
        self.wake.notify_all();
    }

    fn snapshot(&self) -> PoolSnapshot {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let foreground_waiters = state
            .waiters
            .values()
            .filter(|waiter| waiter.priority.current().is_foreground())
            .count();
        PoolSnapshot {
            capacity: state.capacity,
            active: state.active,
            waiters: state.waiters.len(),
            foreground_active: state.foreground_active,
            foreground_waiters,
        }
    }

    fn waiter_effective_priority(
        &self,
        base: TaskPriority,
        enqueued: Instant,
        now: Instant,
    ) -> (TaskPriority, bool) {
        let grace_elapsed = base < TaskPriority::Interactive
            && now.saturating_duration_since(enqueued) >= self.background_grace;
        let effective = if grace_elapsed {
            TaskPriority::Interactive
        } else {
            base
        };
        (effective, grace_elapsed)
    }

    fn waiter_can_fit(
        &self,
        base: TaskPriority,
        units: usize,
        state: &PoolState,
        grace_elapsed: bool,
    ) -> bool {
        // While an Interactive operation (e.g. full-screen RAW decode or
        // interactive directory load) is active anywhere in the broker, pause
        // background tiers (< Visible) from claiming new permits so all CPU
        // cores and disk bandwidth serve the user's immediate interaction.
        if !base.is_foreground() && !grace_elapsed && self.foreground.has_interactive() {
            return false;
        }
        let required = if base.is_foreground() || grace_elapsed {
            units
        } else {
            units
                .saturating_add(state.foreground_reserve)
                .min(state.capacity)
        };
        state.available >= required
    }

    fn acquire(
        self: &Arc<Self>,
        requested: usize,
        priority: WaiterPriority,
        cancelled: &AtomicBool,
    ) -> Option<(ResourcePermit, TaskPriority)> {
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        let requested_units = requested.max(1);
        let enqueued = Instant::now();
        let mut next_heartbeat = Duration::from_secs(10);

        let initial_priority = priority.current();
        let initial_fg = initial_priority
            .is_foreground()
            .then(|| self.foreground.enter(initial_priority));
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.waiters.insert(
            ticket,
            Waiter {
                priority,
                units: requested_units,
                enqueued,
                foreground_guard: initial_fg,
            },
        );

        loop {
            if cancelled.load(Ordering::Acquire) {
                let removed = state.waiters.remove(&ticket);
                let has_others = !state.waiters.is_empty();
                drop(state);
                if has_others {
                    self.wake.notify_all();
                }
                drop(removed);
                return None;
            }

            let now = Instant::now();
            // Snapshot each waiter's priority once per iteration so concurrent
            // `PromotionCell::promote` calls cannot cause torn decisions or
            // misreport the admitted priority.
            let capacity = state.capacity;
            let (my_base, my_enqueued, my_units) = {
                let me = state.waiters.get_mut(&ticket).expect("waiter registered");
                let base = me.priority.current();
                if base.is_foreground() {
                    match &mut me.foreground_guard {
                        Some(guard) if base == TaskPriority::Interactive => {
                            guard.promote_to_interactive();
                        }
                        Some(_) => {}
                        None => {
                            me.foreground_guard = Some(self.foreground.enter(base));
                        }
                    }
                }
                (base, me.enqueued, me.units.min(capacity).max(1))
            };
            let (my_effective, my_grace_elapsed) =
                self.waiter_effective_priority(my_base, my_enqueued, now);
            let my_fits = self.waiter_can_fit(my_base, my_units, &state, my_grace_elapsed);

            let admissible = if my_fits {
                // Strict `(effective_priority, FIFO)` ordering prevents both
                // priority inversion and starvation of older multi-unit waiters
                // by streams of smaller requests.
                let mut blocked_by_other = false;
                for (&other_ticket, other) in &state.waiters {
                    if other_ticket == ticket {
                        continue;
                    }
                    let other_base = other.priority.current();
                    let (other_effective, _) =
                        self.waiter_effective_priority(other_base, other.enqueued, now);
                    if (other_effective, Reverse(other_ticket)) > (my_effective, Reverse(ticket)) {
                        blocked_by_other = true;
                        break;
                    }
                }
                !blocked_by_other
            } else {
                false
            };

            if admissible {
                let mut waiter = state.waiters.remove(&ticket).expect("waiter registered");
                let foreground = my_base.is_foreground();
                let foreground_guard = if foreground {
                    let mut guard = waiter
                        .foreground_guard
                        .take()
                        .unwrap_or_else(|| self.foreground.enter(my_base));
                    if my_base == TaskPriority::Interactive {
                        guard.promote_to_interactive();
                    }
                    Some(guard)
                } else {
                    None
                };
                state.available -= my_units;
                state.active += my_units;
                if foreground {
                    state.foreground_active += 1;
                }
                let waited = now.saturating_duration_since(enqueued);
                if my_base == TaskPriority::Interactive && waited >= Duration::from_millis(100) {
                    crate::trace::slow_event(&format!(
                        "resource broker {}: Interactive waiter delayed {} (active {}/{} · waiters {})",
                        self.name,
                        crate::trace::secs(waited),
                        state.active,
                        state.capacity,
                        state.waiters.len(),
                    ));
                } else if !foreground && waited >= Duration::from_secs(5) {
                    crate::trace::slow_event(&format!(
                        "resource broker {}: {} admitted after {} (available {} · waiters {})",
                        self.name,
                        my_base.label(),
                        crate::trace::secs(waited),
                        state.available,
                        state.waiters.len(),
                    ));
                }
                let wake_next = state.available > 0 && !state.waiters.is_empty();
                drop(state);
                // Drop `waiter` (if it still held anything) AFTER releasing `state`.
                drop(waiter);
                if wake_next {
                    self.wake.notify_all();
                }
                return Some((
                    ResourcePermit {
                        pool: Arc::clone(self),
                        units: my_units,
                        foreground,
                        foreground_guard,
                    },
                    my_base,
                ));
            }

            let waited = now.saturating_duration_since(enqueued);
            let poll = if my_base < TaskPriority::Interactive && !my_grace_elapsed {
                self.background_grace
                    .saturating_sub(waited)
                    .clamp(Duration::from_millis(1), Duration::from_millis(20))
            } else {
                Duration::from_millis(20)
            };
            state = self
                .wake
                .wait_timeout(state, poll)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
            let waited = enqueued.elapsed();
            if !my_base.is_foreground() && waited >= next_heartbeat {
                while next_heartbeat <= waited {
                    next_heartbeat += Duration::from_secs(10);
                }
                crate::trace::slow_event(&format!(
                    "resource broker {}: {} STILL waiting after {} (available {} · waiters {})",
                    self.name,
                    my_base.label(),
                    crate::trace::secs(waited),
                    state.available,
                    state.waiters.len(),
                ));
            }
        }
    }
}

#[cfg(test)]
#[path = "broker_tests.rs"]
mod tests;
