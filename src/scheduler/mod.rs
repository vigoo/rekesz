use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(crate) fn diagnostics_enabled() -> bool {
    std::env::var_os("REKESZ_DIAGNOSTICS").is_some()
}

use futures::channel::oneshot;
use priority_queue::PriorityQueue;

use crate::{
    catalog::DevelopRecipe,
    preview::PreviewState,
    rendering::{RenderIdentity, RenderVariant},
};

mod broker;
pub use broker::{
    BrokerSnapshot, PoolSnapshot, PromotionCell, ResourceBroker, ResourceKind, ResourcePermit,
    TaskPriority, configure_shared_compute_pool, shared_compute_pool,
};

mod tracker;
pub use tracker::{TaskGuard, TrackedTaskKind, TrackedTaskSnapshot, TrackedTaskStatus};

mod maintenance;
pub use maintenance::{
    ForegroundActivity, MaintenanceAdmission, MaintenanceJobStatus, MaintenanceScheduler,
    MaintenanceStats, MaintenanceYield,
};

#[derive(Clone, Debug)]
pub struct JobKey {
    pub path: PathBuf,
    pub variant: RenderVariant,
    pub render_identity: RenderIdentity,
    /// Payload is excluded from key semantics; its canonical digest is already
    /// part of `render_identity` and is verified before rendering.
    pub recipe: Option<Arc<DevelopRecipe>>,
}

impl PartialEq for JobKey {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.variant == other.variant
            && self.render_identity == other.render_identity
    }
}

impl Eq for JobKey {}

impl Hash for JobKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.path.hash(state);
        self.variant.hash(state);
        self.render_identity.hash(state);
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DemandScopeId(pub u64);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PriorityClass {
    Speculative = 0,
    NearViewport = 1,
    Visible = 2,
    Interactive = 3,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct JobPriority {
    pub class: PriorityClass,
    /// Larger values execute first inside a priority class.
    pub rank: i32,
}

impl JobPriority {
    pub const INTERACTIVE: Self = Self {
        class: PriorityClass::Interactive,
        rank: 0,
    };

    pub fn visible(rank: i32) -> Self {
        Self {
            class: PriorityClass::Visible,
            rank,
        }
    }

    pub fn near_viewport(rank: i32) -> Self {
        Self {
            class: PriorityClass::NearViewport,
            rank,
        }
    }

    pub fn speculative(rank: i32) -> Self {
        Self {
            class: PriorityClass::Speculative,
            rank,
        }
    }
}

pub struct JobDemand {
    pub key: JobKey,
    pub priority: JobPriority,
    /// A newly-created UI cache request needs a completion receiver. Existing
    /// loading requests already have one and only refresh their demand.
    pub subscribe: bool,
}

pub enum JobCompletion {
    Finished(PreviewState),
    Cancelled,
}

pub struct Subscription {
    pub key: JobKey,
    pub receiver: oneshot::Receiver<JobCompletion>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SchedulerStats {
    pub queued: usize,
    pub running: usize,
    pub completed: u64,
    pub cancelled: u64,
    pub total_queue_latency_ms: u64,
    pub total_execution_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobSnapshotStatus {
    Running,
    Queued,
    PendingSuccessor,
}

#[derive(Clone, Debug)]
pub struct JobSnapshot {
    pub key: JobKey,
    pub priority: JobPriority,
    pub status: JobSnapshotStatus,
    pub scope_count: usize,
    pub sequence: u64,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SchedulerSnapshot {
    pub jobs: Vec<JobSnapshot>,
    pub queued: usize,
    pub running: usize,
}

type Executor =
    dyn Fn(&JobKey, JobPriority, &Arc<AtomicBool>) -> PreviewState + Send + Sync + 'static;
type PromotableExecutor = dyn Fn(&JobKey, JobPriority, &PromotionCell, &Arc<AtomicBool>) -> PreviewState
    + Send
    + Sync
    + 'static;
type DiskCacheProbe = dyn Fn(&JobKey) -> bool + Send + Sync + 'static;

struct WorkerSlot {
    retire: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

struct WorkerPool {
    active: Vec<WorkerSlot>,
    retired: Vec<JoinHandle<()>>,
    next_id: usize,
}

pub struct RenderScheduler {
    shared: Arc<Shared>,
    workers: Mutex<WorkerPool>,
    maintenance_admission: MaintenanceAdmission,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    executor: Arc<PromotableExecutor>,
    disk_cache_probe: Option<Arc<DiskCacheProbe>>,
    broker: Option<ResourceBroker>,
    aging_interval: Duration,
    maintenance_admission: MaintenanceAdmission,
}

struct State {
    queue: PriorityQueue<JobKey, QueuePriority>,
    jobs: HashMap<JobKey, Job>,
    pending: HashMap<JobKey, Job>,
    next_sequence: u64,
    parallelism: usize,
    running: usize,
    completed: u64,
    cancelled: u64,
    total_queue_latency: Duration,
    total_execution: Duration,
    shutdown: bool,
}

struct Job {
    demands: HashMap<DemandScopeId, JobPriority>,
    subscribers: Vec<Subscriber>,
    status: JobStatus,
    sequence: u64,
    queued_at: Instant,
    cancelled: Arc<AtomicBool>,
    promotion: PromotionCell,
    worker_retire: Option<Arc<AtomicBool>>,
}

struct Subscriber {
    scope: DemandScopeId,
    sender: oneshot::Sender<JobCompletion>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum JobStatus {
    Queued,
    Running,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct QueuePriority {
    class: PriorityClass,
    /// `true` when the job natively holds `class`; `false` when aged up from a
    /// lower class. Keeps aged speculative jobs strictly below fresh
    /// near-viewport overscan rows (whose negative distance ranks would
    /// otherwise lose to `rank = 0` aged speculative jobs).
    native_class: bool,
    rank: i32,
    // Earlier submissions win ties in this max-priority queue.
    sequence: Reverse<u64>,
}

impl QueuePriority {
    fn native(priority: JobPriority, sequence: u64) -> Self {
        Self {
            class: priority.class,
            native_class: true,
            rank: priority.rank,
            sequence: Reverse(sequence),
        }
    }

    fn effective(self) -> JobPriority {
        JobPriority {
            class: self.class,
            rank: self.rank,
        }
    }
}

const DEFAULT_AGING_INTERVAL: Duration = Duration::from_secs(2);

impl RenderScheduler {
    pub fn new(parallelism: usize, executor: Arc<Executor>) -> Self {
        Self::new_internal(
            parallelism,
            DEFAULT_AGING_INTERVAL,
            Arc::new(move |key, priority, _, cancelled| executor(key, priority, cancelled)),
            None,
            None,
        )
    }

    pub fn new_with_disk_cache_probe(
        parallelism: usize,
        executor: Arc<Executor>,
        disk_cache_probe: Arc<DiskCacheProbe>,
    ) -> Self {
        Self::new_internal(
            parallelism,
            DEFAULT_AGING_INTERVAL,
            Arc::new(move |key, priority, _, cancelled| executor(key, priority, cancelled)),
            Some(disk_cache_probe),
            None,
        )
    }

    pub fn new_with_promotion_and_probe(
        parallelism: usize,
        broker: ResourceBroker,
        executor: Arc<PromotableExecutor>,
        disk_cache_probe: Arc<DiskCacheProbe>,
    ) -> Self {
        Self::new_internal(
            parallelism,
            DEFAULT_AGING_INTERVAL,
            executor,
            Some(disk_cache_probe),
            Some(broker),
        )
    }

    #[cfg(test)]
    fn new_with_aging(
        parallelism: usize,
        aging_interval: Duration,
        executor: Arc<Executor>,
    ) -> Self {
        Self::new_internal(
            parallelism,
            aging_interval,
            Arc::new(move |key, priority, _, cancelled| executor(key, priority, cancelled)),
            None,
            None,
        )
    }

    fn new_internal(
        parallelism: usize,
        aging_interval: Duration,
        executor: Arc<PromotableExecutor>,
        disk_cache_probe: Option<Arc<DiskCacheProbe>>,
        broker: Option<ResourceBroker>,
    ) -> Self {
        assert!(parallelism > 0, "render parallelism must be positive");
        let parallelism = parallelism.clamp(1, crate::config::MAX_JOB_PARALLELISM);
        let maintenance_admission = MaintenanceAdmission::new();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: PriorityQueue::new(),
                jobs: HashMap::new(),
                pending: HashMap::new(),
                next_sequence: 0,
                parallelism,
                running: 0,
                completed: 0,
                cancelled: 0,
                total_queue_latency: Duration::ZERO,
                total_execution: Duration::ZERO,
                shutdown: false,
            }),
            wake: Condvar::new(),
            executor,
            disk_cache_probe,
            broker,
            aging_interval,
            maintenance_admission: maintenance_admission.clone(),
        });
        let active = (0..parallelism)
            .map(|index| {
                let shared = shared.clone();
                let retire = Arc::new(AtomicBool::new(false));
                let retire_worker = Arc::clone(&retire);
                let handle = thread::Builder::new()
                    .name(format!("rekesz-render-{index}"))
                    .spawn(move || worker_loop(shared, index, retire_worker))
                    .expect("failed to start render worker");
                WorkerSlot { retire, handle }
            })
            .collect();
        Self {
            shared,
            workers: Mutex::new(WorkerPool {
                active,
                retired: Vec::new(),
                next_id: parallelism,
            }),
            maintenance_admission,
        }
    }

    /// Returns the currently configured render worker count.
    pub fn parallelism(&self) -> usize {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .parallelism
    }

    /// Live-resizes the render worker pool without cancelling or dropping
    /// in-flight jobs. Extra workers retire cleanly after finishing their
    /// current job; new workers start immediately and begin draining the queue.
    pub fn set_parallelism(&self, parallelism: usize) {
        let target = parallelism.clamp(1, crate::config::MAX_JOB_PARALLELISM);
        let mut pool = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.retired.retain(|handle| !handle.is_finished());

        // Hold `shared.state` across `state.parallelism` update AND setting
        // `retire = true` on drained slots (strict lock order `workers -> state`)
        // so retiring workers cannot observe `retire == false` and steal a new
        // job or miss the condvar wakeup.
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.shutdown {
            return;
        }
        state.parallelism = target;

        let current = pool.active.len();
        if target > current {
            for index in current..target {
                let shared = self.shared.clone();
                let retire = Arc::new(AtomicBool::new(false));
                let retire_worker = Arc::clone(&retire);
                let thread_id = pool.next_id;
                pool.next_id = pool.next_id.wrapping_add(1);
                let handle = thread::Builder::new()
                    .name(format!("rekesz-render-{thread_id}"))
                    .spawn(move || worker_loop(shared, index, retire_worker))
                    .expect("failed to start render worker");
                pool.active.push(WorkerSlot { retire, handle });
            }
        } else if target < current {
            let WorkerPool {
                active, retired, ..
            } = &mut *pool;
            for slot in active.drain(target..) {
                slot.retire.store(true, Ordering::Release);
                if !slot.handle.is_finished() {
                    retired.push(slot.handle);
                }
            }
        }
        drop(state);
        drop(pool);
        self.shared.wake.notify_all();
    }

    /// Atomically replaces all demand belonging to `scope` and returns
    /// receivers requested for newly-created UI cache entries.
    pub fn replace_scope(
        &self,
        scope: DemandScopeId,
        demands: Vec<JobDemand>,
    ) -> Vec<Subscription> {
        self.apply_scope_demands(scope, demands, true)
    }

    /// Adds demands to `scope` without removing or re-submitting existing
    /// entries in `scope`. Useful for continuous sliding-window background
    /// queues so already-completed items are never accidentally re-queued.
    pub fn add_to_scope(&self, scope: DemandScopeId, demands: Vec<JobDemand>) -> Vec<Subscription> {
        if demands.is_empty() {
            return Vec::new();
        }
        self.apply_scope_demands(scope, demands, false)
    }

    fn apply_scope_demands(
        &self,
        scope: DemandScopeId,
        demands: Vec<JobDemand>,
        replace_existing: bool,
    ) -> Vec<Subscription> {
        let mut cancelled_senders = Vec::new();
        let mut subscriptions = Vec::new();
        let mut state = self.shared.state.lock().unwrap();

        if replace_existing {
            let desired: HashSet<JobKey> =
                demands.iter().map(|demand| demand.key.clone()).collect();
            let existing_keys: Vec<JobKey> = state
                .jobs
                .iter()
                .filter(|(_, job)| job.demands.contains_key(&scope))
                .map(|(key, _)| key.clone())
                .chain(
                    state
                        .pending
                        .iter()
                        .filter(|(_, job)| job.demands.contains_key(&scope))
                        .map(|(key, _)| key.clone()),
                )
                .collect();
            for key in existing_keys {
                if desired.contains(&key) {
                    continue;
                }
                remove_scope_interest(&mut state, &key, scope, &mut cancelled_senders);
            }
        }

        // Merge duplicate keys in `demands` by taking the highest priority and
        // OR'ing `subscribe` so duplicate entries never downgrade priority or
        // attach redundant subscribers.
        let mut merged_demands: Vec<JobDemand> = Vec::with_capacity(demands.len());
        let mut merged_index: HashMap<JobKey, usize> = HashMap::with_capacity(demands.len());
        for demand in demands {
            if let Some(&idx) = merged_index.get(&demand.key) {
                let existing = &mut merged_demands[idx];
                existing.priority = existing.priority.max(demand.priority);
                existing.subscribe |= demand.subscribe;
            } else {
                merged_index.insert(demand.key.clone(), merged_demands.len());
                merged_demands.push(demand);
            }
        }

        let mut promoted_running = false;
        for demand in merged_demands {
            let needs_successor = state.jobs.get(&demand.key).is_some_and(|job| {
                job.status == JobStatus::Running && job.cancelled.load(Ordering::Acquire)
            });
            if needs_successor || state.pending.contains_key(&demand.key) {
                if !state.pending.contains_key(&demand.key) {
                    let sequence = state.next_sequence;
                    state.next_sequence += 1;
                    state
                        .pending
                        .insert(demand.key.clone(), new_queued_job(sequence));
                }
                add_demand(
                    state.pending.get_mut(&demand.key).unwrap(),
                    scope,
                    &demand,
                    replace_existing,
                    &mut subscriptions,
                );
                continue;
            }
            if !state.jobs.contains_key(&demand.key) {
                let sequence = state.next_sequence;
                state.next_sequence += 1;
                state
                    .jobs
                    .insert(demand.key.clone(), new_queued_job(sequence));
            }
            let job = state.jobs.get_mut(&demand.key).unwrap();
            let promoted = add_demand(job, scope, &demand, replace_existing, &mut subscriptions);
            if promoted && job.status == JobStatus::Running {
                promoted_running = true;
            }
            refresh_queue_priority(&mut state, &demand.key);
        }
        preempt_lower_priority(&mut state);
        // Update maintenance admission while still holding `state` (matching
        // `worker_loop`'s lock order) so a worker finishing the last
        // foreground job cannot lose its `false` update to a stale `true`.
        let foreground_blocked = has_foreground_demand(&state);
        self.maintenance_admission
            .set_foreground_blocked(foreground_blocked);
        drop(state);
        if promoted_running && let Some(broker) = &self.shared.broker {
            broker.notify_pool(ResourceKind::DiskIo);
            broker.notify_pool(ResourceKind::Cpu);
            broker.notify_pool(ResourceKind::RawDecode);
        }
        for sender in cancelled_senders {
            let _ = sender.send(JobCompletion::Cancelled);
        }
        self.shared.wake.notify_all();
        subscriptions
    }

    pub fn clear_scope(&self, scope: DemandScopeId) {
        self.replace_scope(scope, Vec::new());
    }

    pub fn maintenance_admission(&self) -> MaintenanceAdmission {
        self.maintenance_admission.clone()
    }

    pub fn stats(&self) -> SchedulerStats {
        let state = self.shared.state.lock().unwrap();
        SchedulerStats {
            queued: state.queue.len() + state.pending.len(),
            running: state.running,
            completed: state.completed,
            cancelled: state.cancelled,
            total_queue_latency_ms: state.total_queue_latency.as_millis() as u64,
            total_execution_ms: state.total_execution.as_millis() as u64,
        }
    }

    pub fn snapshot(&self) -> SchedulerSnapshot {
        let state = self.shared.state.lock().unwrap();
        let mut running = Vec::new();
        let mut queued = Vec::new();
        for (key, job) in &state.jobs {
            let Some(priority) = effective_priority(job) else {
                continue;
            };
            let mut snapshot = JobSnapshot {
                key: key.clone(),
                priority,
                status: if job.status == JobStatus::Running {
                    JobSnapshotStatus::Running
                } else {
                    JobSnapshotStatus::Queued
                },
                scope_count: job.demands.len(),
                sequence: job.sequence,
                cancelled: job.cancelled.load(Ordering::Acquire),
            };
            if job.status == JobStatus::Running {
                running.push(snapshot);
            } else {
                let dispatch_priority = state
                    .queue
                    .get_priority(key)
                    .copied()
                    .unwrap_or_else(|| QueuePriority::native(priority, job.sequence));
                snapshot.priority = dispatch_priority.effective();
                queued.push((dispatch_priority, snapshot));
            }
        }
        running.sort_by_key(|job| job.sequence);
        queued.sort_by(|(left, _), (right, _)| right.cmp(left));

        let mut pending = state
            .pending
            .iter()
            .filter_map(|(key, job)| {
                Some(JobSnapshot {
                    key: key.clone(),
                    priority: effective_priority(job)?,
                    status: JobSnapshotStatus::PendingSuccessor,
                    scope_count: job.demands.len(),
                    sequence: job.sequence,
                    cancelled: job.cancelled.load(Ordering::Acquire),
                })
            })
            .collect::<Vec<_>>();
        pending.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.sequence.cmp(&right.sequence))
        });

        let running_count = running.len();
        let queued_count = queued.len() + pending.len();
        let mut jobs = running;
        jobs.extend(queued.into_iter().map(|(_, job)| job));
        jobs.extend(pending);
        SchedulerSnapshot {
            jobs,
            queued: queued_count,
            running: running_count,
        }
    }

    pub fn has_foreground_work(&self) -> bool {
        let state = self.shared.state.lock().unwrap();
        has_foreground_demand(&state)
    }
}

fn has_foreground_demand(state: &State) -> bool {
    state
        .jobs
        .values()
        .chain(state.pending.values())
        .any(|job| {
            effective_priority(job).is_some_and(|priority| priority.class >= PriorityClass::Visible)
        })
}

fn job_is_retiring(job: &Job) -> bool {
    job.worker_retire
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
}

fn preempt_lower_priority(state: &mut State) {
    // Derive needed worker slots directly from all currently queued foreground
    // jobs so in-place priority updates on already-running jobs never cause
    // spurious preemption and back-to-back `replace_scope` calls never
    // double-count idle/cancelling slots. Exclude retiring workers from both
    // slot counts and preemption targets because cancelling a retiring worker
    // causes it to exit rather than pick up the queued foreground job.
    let mut queued_foreground: Vec<JobPriority> = state
        .queue
        .iter()
        .filter(|(_, priority)| priority.class >= PriorityClass::Visible)
        .map(|(_, priority)| priority.effective())
        .collect();
    if queued_foreground.is_empty() {
        return;
    }
    queued_foreground.sort_by(|left, right| right.cmp(left));
    let active_running = state
        .jobs
        .values()
        .filter(|job| job.status == JobStatus::Running && !job_is_retiring(job))
        .count();
    let idle_workers = state.parallelism.saturating_sub(active_running);
    let already_cancelling = state
        .jobs
        .values()
        .filter(|job| {
            job.status == JobStatus::Running
                && !job_is_retiring(job)
                && job.cancelled.load(Ordering::Acquire)
        })
        .count();
    let available_slots = idle_workers.saturating_add(already_cancelling);
    if queued_foreground.len() <= available_slots {
        return;
    }

    for &incoming_priority in &queued_foreground[available_slots..] {
        let candidate = state
            .jobs
            .iter()
            .filter(|(_, job)| {
                job.status == JobStatus::Running
                    && !job_is_retiring(job)
                    && !job.cancelled.load(Ordering::Acquire)
                    && effective_priority(job)
                        .is_some_and(|priority| priority.class < incoming_priority.class)
            })
            .min_by_key(|(_, job)| (effective_priority(job), Reverse(job.sequence)))
            .map(|(key, _)| key.clone());
        let Some(key) = candidate else {
            break;
        };

        let (demands, subscribers) = {
            let job = state.jobs.get_mut(&key).unwrap();
            job.cancelled.store(true, Ordering::Release);
            (
                std::mem::take(&mut job.demands),
                std::mem::take(&mut job.subscribers),
            )
        };
        if demands.is_empty() {
            continue;
        }

        if let Some(successor) = state.pending.get_mut(&key) {
            for (scope, priority) in demands {
                successor
                    .demands
                    .entry(scope)
                    .and_modify(|existing| *existing = (*existing).max(priority))
                    .or_insert(priority);
            }
            successor.subscribers.extend(subscribers);
            continue;
        }
        let sequence = state.next_sequence;
        state.next_sequence += 1;
        let mut successor = new_queued_job(sequence);
        successor.demands = demands;
        successor.subscribers = subscribers;
        state.pending.insert(key, successor);
    }
}

impl Drop for RenderScheduler {
    fn drop(&mut self) {
        let diagnostics = diagnostics_enabled();
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.cancelled += state.queue.len() as u64 + state.pending.len() as u64;
            state.shutdown = true;
            for job in state.jobs.values() {
                job.cancelled.store(true, Ordering::Release);
            }
            for job in state.pending.values() {
                job.cancelled.store(true, Ordering::Release);
            }
            self.maintenance_admission.set_foreground_blocked(false);
        }
        self.shared.wake.notify_all();
        let workers: Vec<JoinHandle<()>> = {
            let mut pool = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut all = Vec::with_capacity(pool.active.len() + pool.retired.len());
            for slot in pool.active.drain(..) {
                slot.retire.store(true, Ordering::Release);
                all.push(slot.handle);
            }
            all.append(&mut pool.retired);
            all
        };
        if !workers.is_empty() {
            // PictureBrowser is dropped on the UI thread. Reap workers without
            // blocking window shutdown on a currently non-preemptible RAW call.
            let shared = self.shared.clone();
            let _ = thread::Builder::new()
                .name("rekesz-render-reaper".into())
                .spawn(move || {
                    for worker in workers {
                        let _ = worker.join();
                    }
                    if diagnostics {
                        let state = shared
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        eprintln!(
                            "rekesz scheduler: completed={}, cancelled={}, queue-ms={}, execution-ms={}",
                            state.completed,
                            state.cancelled,
                            state.total_queue_latency.as_millis(),
                            state.total_execution.as_millis(),
                        );
                    }
                });
        }
    }
}

fn effective_priority(job: &Job) -> Option<JobPriority> {
    job.demands.values().copied().max()
}

fn new_queued_job(sequence: u64) -> Job {
    Job {
        demands: HashMap::new(),
        subscribers: Vec::new(),
        status: JobStatus::Queued,
        sequence,
        queued_at: Instant::now(),
        cancelled: Arc::new(AtomicBool::new(false)),
        promotion: PromotionCell::new(TaskPriority::Speculative),
        worker_retire: None,
    }
}

fn add_demand(
    job: &mut Job,
    scope: DemandScopeId,
    demand: &JobDemand,
    replace_existing: bool,
    subscriptions: &mut Vec<Subscription>,
) -> bool {
    if replace_existing {
        job.demands.insert(scope, demand.priority);
    } else {
        job.demands
            .entry(scope)
            .and_modify(|existing| *existing = (*existing).max(demand.priority))
            .or_insert(demand.priority);
    }
    // Only promote `job.promotion` once the job is actively `Running`; queued
    // jobs initialize a fresh `PromotionCell` upon dispatch in `worker_loop` so
    // temporary foreground interest that disappears before execution never
    // permanently pins the job at foreground priority.
    let promoted = if job.status == JobStatus::Running {
        job.promotion
            .promote(TaskPriority::from(demand.priority.class))
    } else {
        false
    };
    if demand.subscribe {
        let (sender, receiver) = oneshot::channel();
        job.subscribers.push(Subscriber { scope, sender });
        subscriptions.push(Subscription {
            key: demand.key.clone(),
            receiver,
        });
    }
    promoted
}

fn refresh_queue_priority(state: &mut State, key: &JobKey) {
    let Some(job) = state.jobs.get(key) else {
        return;
    };
    if job.status != JobStatus::Queued {
        return;
    }
    if let Some(effective) = effective_priority(job) {
        state
            .queue
            .push(key.clone(), QueuePriority::native(effective, job.sequence));
    }
}

fn age_queued_jobs(state: &mut State, interval: Duration) {
    if interval.is_zero() {
        return;
    }
    let now = Instant::now();
    let updates: Vec<(JobKey, QueuePriority)> = state
        .queue
        .iter()
        .filter_map(|(key, current)| {
            let job = state.jobs.get(key)?;
            let base = effective_priority(job)?;
            if base.class >= PriorityClass::NearViewport {
                return None;
            }
            let steps = (now.duration_since(job.queued_at).as_nanos() / interval.as_nanos().max(1))
                .min(3) as u8;
            let aged = (base.class as u8 + steps).min(PriorityClass::NearViewport as u8);
            let class = match aged {
                0 => PriorityClass::Speculative,
                _ => PriorityClass::NearViewport,
            };
            let next = QueuePriority {
                class,
                native_class: class == base.class,
                rank: base.rank,
                sequence: Reverse(job.sequence),
            };
            (next != *current).then(|| (key.clone(), next))
        })
        .collect();
    for (key, next) in updates {
        state.queue.change_priority(&key, next);
    }
}

fn remove_scope_interest(
    state: &mut State,
    key: &JobKey,
    scope: DemandScopeId,
    cancelled_senders: &mut Vec<oneshot::Sender<JobCompletion>>,
) {
    let mut remove_pending = false;
    if let Some(job) = state.pending.get_mut(key) {
        job.demands.remove(&scope);
        if let Some((&replacement_scope, _)) =
            job.demands.iter().max_by_key(|(_, priority)| *priority)
        {
            for subscriber in &mut job.subscribers {
                if subscriber.scope == scope {
                    subscriber.scope = replacement_scope;
                }
            }
        } else {
            cancelled_senders.extend(
                job.subscribers
                    .drain(..)
                    .map(|subscriber| subscriber.sender),
            );
        }
        remove_pending = job.demands.is_empty();
    }
    if remove_pending {
        state.cancelled += 1;
        state.pending.remove(key);
    }

    let mut remove_queued = false;
    if let Some(job) = state.jobs.get_mut(key) {
        job.demands.remove(&scope);
        if let Some((&replacement_scope, _)) =
            job.demands.iter().max_by_key(|(_, priority)| *priority)
        {
            for subscriber in &mut job.subscribers {
                if subscriber.scope == scope {
                    // The subscription represents delivery into the shared
                    // memory cache, not ownership by one viewport. Preserve it
                    // across near/speculative -> visible scope handoffs.
                    subscriber.scope = replacement_scope;
                }
            }
        } else {
            cancelled_senders.extend(
                job.subscribers
                    .drain(..)
                    .map(|subscriber| subscriber.sender),
            );
        }
        if job.demands.is_empty() {
            job.cancelled.store(true, Ordering::Release);
            remove_queued = job.status == JobStatus::Queued;
        }
    }
    if remove_queued {
        state.cancelled += 1;
        state.queue.remove(key);
        state.jobs.remove(key);
    } else {
        refresh_queue_priority(state, key);
    }
}

fn pop_next_job(state: &mut State, foreground_only: bool) -> Option<(JobKey, JobPriority)> {
    if !foreground_only {
        return state
            .queue
            .pop()
            .map(|(key, priority)| (key, priority.effective()));
    }
    let key = state
        .queue
        .iter()
        .filter(|(_, priority)| priority.class >= PriorityClass::Visible)
        .max_by_key(|(_, priority)| **priority)
        .map(|(key, _)| key.clone())?;
    let priority = state.queue.remove(&key)?.1.effective();
    Some((key, priority))
}

fn worker_loop(shared: Arc<Shared>, worker_index: usize, retire: Arc<AtomicBool>) {
    loop {
        let (key, mut priority, promotion, cancellation, has_subscribers, started_at) = {
            let mut state = shared.state.lock().unwrap();
            loop {
                if state.shutdown || retire.load(Ordering::Acquire) {
                    return;
                }
                // With more than one slot, keep worker 0 free of near and
                // speculative work. It may serve visible thumbnails while the
                // user is looking at the grid; opening an image clears that
                // scope and cooperatively cancels the thumbnail if necessary.
                let foreground_only = state.parallelism > 1 && worker_index == 0;
                if !foreground_only {
                    age_queued_jobs(&mut state, shared.aging_interval);
                }
                if let Some((key, priority)) = pop_next_job(&mut state, foreground_only) {
                    let (promotion, cancellation, has_subscribers, queue_latency) = {
                        let Some(job) = state.jobs.get_mut(&key) else {
                            continue;
                        };
                        job.status = JobStatus::Running;
                        job.promotion = PromotionCell::new(TaskPriority::from(priority.class));
                        job.worker_retire = Some(Arc::clone(&retire));
                        (
                            job.promotion.clone(),
                            job.cancelled.clone(),
                            !job.subscribers.is_empty(),
                            job.queued_at.elapsed(),
                        )
                    };
                    state.total_queue_latency += queue_latency;
                    state.running += 1;
                    break (
                        key,
                        priority,
                        promotion,
                        cancellation,
                        has_subscribers,
                        Instant::now(),
                    );
                }
                state = shared.wake.wait(state).unwrap();
            }
        };

        // Disk-only speculative prefetch jobs have no in-memory subscriber: if
        // the derivative is already on disk, skip decode/BGRA swizzle/write
        // unless a subscriber attached while probing. Whether the probe hits,
        // misses, or panics, refresh `priority` if a foreground demand attached
        // while probing.
        if !has_subscribers && let Some(probe) = &shared.disk_cache_probe {
            let hit = catch_unwind(AssertUnwindSafe(|| probe(&key))).unwrap_or(false);
            let skipped = {
                let mut state = shared.state.lock().unwrap();
                let still_unsubscribed = state
                    .jobs
                    .get(&key)
                    .is_none_or(|job| job.subscribers.is_empty());
                if hit && still_unsubscribed {
                    state.running = state.running.saturating_sub(1);
                    state.total_execution += started_at.elapsed();
                    let removed = state.jobs.remove(&key);
                    let cancelled = cancellation.load(Ordering::Acquire)
                        || removed.is_none_or(|job| job.demands.is_empty());
                    if cancelled {
                        state.cancelled += 1;
                    } else {
                        state.completed += 1;
                    }
                    if !state.shutdown
                        && let Some(successor) = state.pending.remove(&key)
                        && !successor.demands.is_empty()
                    {
                        state.jobs.insert(key.clone(), successor);
                        refresh_queue_priority(&mut state, &key);
                        preempt_lower_priority(&mut state);
                    }
                    let foreground_blocked = !state.shutdown && has_foreground_demand(&state);
                    shared
                        .maintenance_admission
                        .set_foreground_blocked(foreground_blocked);
                    true
                } else {
                    // Refresh `priority` so a foreground subscriber that
                    // attached mid-probe does not execute at the stale
                    // speculative priority (whether the probe hit or missed).
                    if let Some(promoted) = state.jobs.get(&key).and_then(effective_priority) {
                        priority = promoted;
                        promotion.promote(TaskPriority::from(promoted.class));
                    }
                    false
                }
            };
            if skipped {
                shared.wake.notify_all();
                continue;
            }
        }

        let result = catch_unwind(AssertUnwindSafe(|| {
            (shared.executor)(&key, priority, &promotion, &cancellation)
        }))
        .unwrap_or_else(|_| PreviewState::Error("render worker panicked".into()));

        let (subscribers, completion) = {
            let mut state = shared.state.lock().unwrap();
            state.running = state.running.saturating_sub(1);
            state.total_execution += started_at.elapsed();
            let Some(mut job) = state.jobs.remove(&key) else {
                continue;
            };
            let cancelled = cancellation.load(Ordering::Acquire) || job.demands.is_empty();
            // If a preempted/cancelled render still finished with a valid
            // `Loaded` preview AND a live successor for the exact same
            // content-addressed `JobKey` is waiting in `pending`, deliver the
            // completed image instead of discarding it and re-decoding.
            let (subscribers, completion) = if !state.shutdown
                && cancelled
                && matches!(result, PreviewState::Loaded(_))
                && state
                    .pending
                    .get(&key)
                    .is_some_and(|successor| !successor.demands.is_empty())
            {
                let successor = state.pending.remove(&key).unwrap();
                state.completed += 1;
                job.subscribers.extend(successor.subscribers);
                (job.subscribers, Some(result))
            } else {
                if cancelled {
                    state.cancelled += 1;
                } else {
                    state.completed += 1;
                }
                if !state.shutdown
                    && let Some(successor) = state.pending.remove(&key)
                    && !successor.demands.is_empty()
                {
                    state.jobs.insert(key.clone(), successor);
                    refresh_queue_priority(&mut state, &key);
                    preempt_lower_priority(&mut state);
                }
                (job.subscribers, if cancelled { None } else { Some(result) })
            };
            let foreground_blocked = !state.shutdown && has_foreground_demand(&state);
            shared
                .maintenance_admission
                .set_foreground_blocked(foreground_blocked);
            (subscribers, completion)
        };
        for subscriber in subscribers {
            let message = completion
                .as_ref()
                .cloned()
                .map(JobCompletion::Finished)
                .unwrap_or(JobCompletion::Cancelled);
            let _ = subscriber.sender.send(message);
        }
        shared.wake.notify_all();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
