use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use test_r::test;

use super::*;

fn scaled_budget(budget: Duration) -> Duration {
    let scale = std::env::var("REKESZ_TEST_TIMING_SCALE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(1.0);
    budget.mul_f64(scale)
}

fn wait_for_waiters(broker: &ResourceBroker, kind: ResourceKind, expected: usize) {
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    loop {
        let snapshot = broker.snapshot();
        let waiters = match kind {
            ResourceKind::Cpu => snapshot.cpu.waiters,
            ResourceKind::RawDecode => snapshot.raw_decode.waiters,
            ResourceKind::DiskIo => snapshot.disk_io.waiters,
        };
        if waiters >= expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} waiters on {kind:?} (got {waiters})"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn six_tier_priority_order_is_strict() {
    let broker = ResourceBroker::with_pool_config((2, 0), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held_a = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();
    let held_b = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let order = [
        TaskPriority::Maintenance,
        TaskPriority::Speculative,
        TaskPriority::NearViewport,
        TaskPriority::UserBatch,
        TaskPriority::Visible,
        TaskPriority::Interactive,
    ];
    let (tx, rx) = mpsc::channel();
    let mut handles = Vec::new();
    for (idx, priority) in order.into_iter().enumerate() {
        let worker_broker = broker.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_tx = tx.clone();
        handles.push(thread::spawn(move || {
            let _permit = worker_broker
                .acquire(ResourceKind::Cpu, priority, &worker_cancelled)
                .unwrap();
            worker_tx.send(priority).unwrap();
        }));
        wait_for_waiters(&broker, ResourceKind::Cpu, idx + 1);
    }

    // Drop one permit first so only the top tier (`Interactive`) can be
    // admitted, then drop the second permit so the remaining tiers drain.
    drop(held_b);
    let first = rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(first, TaskPriority::Interactive);

    drop(held_a);
    let mut observed = vec![first];
    for _ in 1..order.len() {
        observed.push(
            rx.recv_timeout(scaled_budget(Duration::from_secs(2)))
                .unwrap(),
        );
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(observed.len(), 6);
}

#[test]
fn strict_single_slot_drain_matches_all_six_tiers() {
    let broker = ResourceBroker::with_pool_config((1, 0), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let tiers = [
        TaskPriority::Maintenance,
        TaskPriority::Speculative,
        TaskPriority::NearViewport,
        TaskPriority::UserBatch,
        TaskPriority::Visible,
        TaskPriority::Interactive,
    ];
    let (tx, rx) = mpsc::channel();
    let mut release_channels = Vec::new();
    let mut handles = Vec::new();
    for (idx, priority) in tiers.into_iter().enumerate() {
        let (rel_tx, rel_rx) = mpsc::channel();
        release_channels.push((priority, rel_tx));
        let worker_broker = broker.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_tx = tx.clone();
        handles.push(thread::spawn(move || {
            let permit = worker_broker
                .acquire(ResourceKind::Cpu, priority, &worker_cancelled)
                .unwrap();
            worker_tx.send(priority).unwrap();
            let _ = rel_rx.recv();
            drop(permit);
        }));
        wait_for_waiters(&broker, ResourceKind::Cpu, idx + 1);
    }

    drop(held);
    let expected = [
        TaskPriority::Interactive,
        TaskPriority::Visible,
        TaskPriority::UserBatch,
        TaskPriority::NearViewport,
        TaskPriority::Speculative,
        TaskPriority::Maintenance,
    ];
    for expected_tier in expected {
        let got = rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(got, expected_tier);
        let (_, rel_tx) = release_channels
            .iter()
            .find(|(tier, _)| *tier == got)
            .unwrap();
        let _ = rel_tx.send(());
    }
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn visible_uses_all_slots_without_reserve_stall_but_yields_to_interactive() {
    let broker = ResourceBroker::new(2, 1, 2);
    let cancelled = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let first = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancelled)
        .unwrap();
    let second = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancelled)
        .unwrap();
    assert!(
        started.elapsed() < scaled_budget(Duration::from_millis(200)),
        "Visible must claim all slots immediately when no Interactive waiter is queued"
    );

    let (tx, rx) = mpsc::channel();
    let visible = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        let tx = tx.clone();
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancelled)
                .unwrap();
            tx.send("visible").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 1);

    let interactive = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
                .unwrap();
            tx.send("interactive").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 2);

    drop(first);
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "interactive"
    );
    drop(second);
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "visible"
    );
    interactive.join().unwrap();
    visible.join().unwrap();
}

#[test]
fn non_foreground_leaves_reserve_slot_for_foreground() {
    let broker = ResourceBroker::with_pool_config((4, 2), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = AtomicBool::new(false);
    let background = broker
        .acquire_units(ResourceKind::Cpu, 2, TaskPriority::Maintenance, &cancelled)
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let contender = {
        let broker = broker.clone();
        thread::spawn(move || {
            let cancelled = AtomicBool::new(false);
            let _permit = broker
                .acquire_units(ResourceKind::Cpu, 2, TaskPriority::UserBatch, &cancelled)
                .unwrap();
            tx.send("batch").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 1);
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(50)))
            .is_err(),
        "non-foreground waiter must respect foreground reserve"
    );

    let interactive = broker
        .acquire_units(ResourceKind::Cpu, 2, TaskPriority::Interactive, &cancelled)
        .unwrap();
    drop(interactive);
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(50)))
            .is_err()
    );

    drop(background);
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "batch"
    );
    contender.join().unwrap();
}

#[test]
fn aged_background_waiter_admits_after_grace_despite_foreground_reserve() {
    let broker =
        ResourceBroker::with_pool_config((2, 1), (1, 0), (1, 0), Duration::from_millis(120));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();
    let started = Instant::now();
    let background = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            broker
                .acquire(ResourceKind::Cpu, TaskPriority::Maintenance, &cancelled)
                .is_some()
        })
    };
    assert!(
        background.join().unwrap(),
        "aged background waiter must be admitted into reserve once grace expires"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "background waiter should have waited for the grace window"
    );
    drop(held);
}

#[test]
fn waiting_is_cancellable_and_wakes_lower_priority_waiters() {
    let broker = ResourceBroker::with_pool_config((2, 1), (1, 0), (1, 0), Duration::from_secs(60));
    let held = broker
        .acquire(
            ResourceKind::Cpu,
            TaskPriority::Interactive,
            &AtomicBool::new(false),
        )
        .unwrap();
    let high_cancelled = Arc::new(AtomicBool::new(false));
    let high = {
        let broker = broker.clone();
        let high_cancelled = Arc::clone(&high_cancelled);
        thread::spawn(move || {
            broker
                .acquire_units(
                    ResourceKind::Cpu,
                    2,
                    TaskPriority::Interactive,
                    &high_cancelled,
                )
                .is_none()
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 1);

    let (tx, rx) = mpsc::channel();
    let visible = {
        let broker = broker.clone();
        thread::spawn(move || {
            let _permit = broker
                .acquire(
                    ResourceKind::Cpu,
                    TaskPriority::Visible,
                    &AtomicBool::new(false),
                )
                .unwrap();
            tx.send("visible").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 2);

    // Visible is blocked while Interactive(2) is waiting; cancelling Interactive
    // must immediately wake and admit Visible into the free slot.
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(40)))
            .is_err()
    );
    high_cancelled.store(true, Ordering::Release);
    assert!(high.join().unwrap());
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "visible"
    );
    visible.join().unwrap();
    drop(held);
}

#[test]
fn promotable_waiter_claims_reserve_immediately_when_promoted() {
    let broker = ResourceBroker::with_pool_config((1, 0), (1, 0), (2, 1), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let _held = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let cell = PromotionCell::new(TaskPriority::Speculative);
    let (tx, rx) = mpsc::channel();
    let waiter = {
        let broker = broker.clone();
        let cell = cell.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let (_permit, effective) = broker
                .acquire_promotable(ResourceKind::DiskIo, cell, &cancelled)
                .unwrap();
            tx.send(effective).unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::DiskIo, 1);
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(40)))
            .is_err(),
        "Speculative waiter must wait while only the foreground reserve slot is free"
    );

    assert!(cell.promote(TaskPriority::Interactive));
    broker.notify_pool(ResourceKind::DiskIo);
    let effective = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(effective, TaskPriority::Interactive);
    waiter.join().unwrap();
}

#[test]
fn snapshot_tracks_active_waiters_and_foreground_activity() {
    let broker = ResourceBroker::new(2, 1, 2);
    let cancelled = AtomicBool::new(false);
    assert!(!broker.has_foreground_activity());
    let bg = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Maintenance, &cancelled)
        .unwrap();
    assert!(!broker.has_foreground_activity());
    let snap = broker.snapshot();
    assert_eq!(snap.cpu.capacity, 2);
    assert_eq!(snap.cpu.active, 1);
    assert_eq!(snap.cpu.foreground_active, 0);

    let fg = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancelled)
        .unwrap();
    assert!(broker.has_foreground_activity());
    let snap = broker.snapshot();
    assert_eq!(snap.cpu.active, 2);
    assert_eq!(snap.cpu.foreground_active, 1);

    drop(fg);
    assert!(!broker.has_foreground_activity());
    drop(bg);
    assert_eq!(broker.snapshot().cpu.active, 0);
}

#[test]
fn non_foreground_multi_unit_request_admits_immediately_on_idle_pool() {
    let broker = ResourceBroker::with_pool_config((2, 1), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = AtomicBool::new(false);
    let started = Instant::now();
    let permit = broker
        .acquire_units(ResourceKind::Cpu, 2, TaskPriority::UserBatch, &cancelled)
        .unwrap();
    assert!(
        started.elapsed() < scaled_budget(Duration::from_millis(200)),
        "multi-unit non-foreground request must not stall for grace on an idle pool"
    );
    assert_eq!(broker.snapshot().cpu.active, 2);
    drop(permit);
}

#[test]
fn aged_background_waiter_admits_ahead_of_fresher_interactive_waiter() {
    let broker =
        ResourceBroker::with_pool_config((1, 0), (1, 0), (1, 0), Duration::from_millis(80));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let background = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        let tx = tx.clone();
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::Cpu, TaskPriority::Maintenance, &cancelled)
                .unwrap();
            tx.send("aged-maintenance").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 1);

    // Wait past grace so the maintenance waiter has aged to effective Interactive
    // with an earlier ticket than the freshly arriving Interactive waiter.
    thread::sleep(Duration::from_millis(120));

    let interactive = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
                .unwrap();
            tx.send("fresh-interactive").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 2);

    drop(held);
    let first = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    let second = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(first, "aged-maintenance");
    assert_eq!(second, "fresh-interactive");
    background.join().unwrap();
    interactive.join().unwrap();
}

#[test]
fn older_multi_unit_interactive_waiter_is_not_starved_by_smaller_waiter() {
    let broker = ResourceBroker::with_pool_config((2, 1), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let big = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        let tx = tx.clone();
        thread::spawn(move || {
            let _permit = broker
                .acquire_units(ResourceKind::Cpu, 2, TaskPriority::Interactive, &cancelled)
                .unwrap();
            tx.send("big").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 1);

    let small = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
                .unwrap();
            tx.send("small").unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::Cpu, 2);

    // While `held` keeps `available == 1`, `small` must not jump ahead of older `big`.
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(50)))
            .is_err()
    );

    drop(held);
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "big"
    );
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "small"
    );
    big.join().unwrap();
    small.join().unwrap();
}

#[test]
fn promoting_speculative_to_visible_updates_foreground_tracking_and_beats_user_batch() {
    let broker = ResourceBroker::with_pool_config((1, 0), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let (hold_tx, hold_rx) = mpsc::channel();
    let batch = {
        let broker = broker.clone();
        let cancelled = Arc::clone(&cancelled);
        let tx = tx.clone();
        thread::spawn(move || {
            let _permit = broker
                .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, &cancelled)
                .unwrap();
            tx.send(("batch", TaskPriority::UserBatch)).unwrap();
        })
    };
    wait_for_waiters(&broker, ResourceKind::DiskIo, 1);

    let cell = PromotionCell::new(TaskPriority::Speculative);
    let promoted = {
        let broker = broker.clone();
        let cell = cell.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let (permit, effective) = broker
                .acquire_promotable(ResourceKind::DiskIo, cell, &cancelled)
                .unwrap();
            tx.send(("promoted", effective)).unwrap();
            let _ = hold_rx.recv();
            drop(permit);
        })
    };
    wait_for_waiters(&broker, ResourceKind::DiskIo, 2);
    assert_eq!(broker.snapshot().disk_io.foreground_waiters, 0);

    assert!(cell.promote(TaskPriority::Visible));
    broker.notify_pool(ResourceKind::DiskIo);
    assert_eq!(broker.snapshot().disk_io.foreground_waiters, 1);

    drop(held);
    let (who, effective) = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(who, "promoted");
    assert_eq!(effective, TaskPriority::Visible);
    assert_eq!(broker.snapshot().disk_io.foreground_active, 1);
    assert!(broker.has_foreground_activity());

    hold_tx.send(()).unwrap();
    let (second, _) = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(second, "batch");
    promoted.join().unwrap();
    batch.join().unwrap();
}

#[test]
fn dropping_multi_unit_permit_wakes_multiple_smaller_waiters() {
    let broker = ResourceBroker::with_pool_config((2, 0), (1, 0), (1, 0), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire_units(ResourceKind::Cpu, 2, TaskPriority::Interactive, &cancelled)
        .unwrap();

    let (tx, rx) = mpsc::channel();
    let mut handles = Vec::new();
    for idx in 0..2 {
        let worker_broker = broker.clone();
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_tx = tx.clone();
        handles.push(thread::spawn(move || {
            let _permit = worker_broker
                .acquire(ResourceKind::Cpu, TaskPriority::Visible, &worker_cancelled)
                .unwrap();
            worker_tx.send(idx).unwrap();
        }));
        wait_for_waiters(&broker, ResourceKind::Cpu, idx + 1);
    }

    drop(held);
    let a = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    let b = rx
        .recv_timeout(scaled_budget(Duration::from_secs(1)))
        .unwrap();
    assert_ne!(a, b);
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn pre_cancelled_acquire_returns_none_immediately() {
    let broker = ResourceBroker::new(1, 1, 1);
    let cancelled = AtomicBool::new(true);
    assert!(
        broker
            .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
            .is_none()
    );
    assert_eq!(broker.snapshot().cpu.active, 0);
    assert_eq!(broker.snapshot().cpu.waiters, 0);
}

#[test]
fn bound_maintenance_admission_blocks_while_foreground_permit_active_and_resumes_on_drop() {
    let broker = ResourceBroker::new(2, 1, 2);
    let admission = MaintenanceAdmission::new();
    broker.bind_maintenance_admission(&admission);
    let cancelled = AtomicBool::new(false);

    // Non-foreground permits (UserBatch / Maintenance) must not gate maintenance.
    let batch = broker
        .acquire(ResourceKind::Cpu, TaskPriority::UserBatch, &cancelled)
        .unwrap();
    assert!(!admission.snapshot().foreground_blocked);
    drop(batch);

    // Foreground permits (Visible / Interactive) must immediately gate maintenance.
    let visible = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancelled)
        .unwrap();
    assert!(admission.snapshot().foreground_blocked);

    let (tx, rx) = mpsc::channel();
    let maintenance = {
        let admission = admission.clone();
        thread::spawn(move || {
            let cancelled = AtomicBool::new(false);
            admission
                .run_maintenance(0, &cancelled, || {
                    tx.send("admitted").unwrap();
                })
                .unwrap();
        })
    };
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(60)))
            .is_err(),
        "maintenance must stay gated while a foreground ResourceBroker permit is active"
    );

    drop(visible);
    assert!(!admission.snapshot().foreground_blocked);
    assert_eq!(
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        "admitted"
    );
    maintenance.join().unwrap();
}

#[test]
fn notify_pool_synchronously_blocks_bound_maintenance_admission_on_promotion() {
    let broker = ResourceBroker::with_pool_config((1, 0), (1, 0), (1, 0), Duration::from_secs(60));
    let admission = MaintenanceAdmission::new();
    broker.bind_maintenance_admission(&admission);
    let cancelled = Arc::new(AtomicBool::new(false));
    let held = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::UserBatch, &cancelled)
        .unwrap();
    assert!(!admission.snapshot().foreground_blocked);

    let cell = PromotionCell::new(TaskPriority::Speculative);
    let waiter = {
        let broker = broker.clone();
        let cell = cell.clone();
        let cancelled = Arc::clone(&cancelled);
        thread::spawn(move || {
            let _ = broker.acquire_promotable(ResourceKind::DiskIo, cell, &cancelled);
        })
    };
    wait_for_waiters(&broker, ResourceKind::DiskIo, 1);
    assert!(!admission.snapshot().foreground_blocked);

    // Promote + notify_pool must mark `MaintenanceAdmission` foreground-blocked
    // synchronously on the calling thread, even while `held` keeps the waiter
    // parked.
    assert!(cell.promote(TaskPriority::Interactive));
    broker.notify_pool(ResourceKind::DiskIo);
    assert!(
        admission.snapshot().foreground_blocked,
        "notify_pool must synchronously activate ForegroundGate for promoted waiters"
    );

    cancelled.store(true, Ordering::Release);
    drop(held);
    waiter.join().unwrap();
    assert!(!admission.snapshot().foreground_blocked);
}

#[test]
fn tracked_tasks_register_sort_update_cancel_and_remove_on_drop() {
    let broker = ResourceBroker::new(2, 1, 2);
    assert!(broker.tracked_tasks().is_empty());

    let cancel_a = Arc::new(AtomicBool::new(false));
    let guard_a = broker.track_task(
        crate::scheduler::TrackedTaskKind::Metadata,
        "Reading metadata",
        TaskPriority::NearViewport,
        crate::scheduler::TrackedTaskStatus::Queued,
        Some(Arc::clone(&cancel_a)),
    );
    let guard_b = broker.track_task(
        crate::scheduler::TrackedTaskKind::DirectoryScan,
        "Scanning Photos",
        TaskPriority::Interactive,
        crate::scheduler::TrackedTaskStatus::Running,
        None,
    );
    let guard_c = broker.track_task(
        crate::scheduler::TrackedTaskKind::Import,
        "Importing 12 photos",
        TaskPriority::UserBatch,
        crate::scheduler::TrackedTaskStatus::Running,
        None,
    );

    let snap = broker.tracked_tasks();
    assert_eq!(snap.len(), 3);
    // Running tasks sort before Queued; within Running, higher TaskPriority first.
    assert_eq!(snap[0].id, guard_b.id());
    assert_eq!(snap[1].id, guard_c.id());
    assert_eq!(snap[2].id, guard_a.id());
    assert!(snap[2].cancellable);
    assert!(!snap[2].cancelled);
    assert!(!snap[0].cancellable);

    guard_a.set_status(crate::scheduler::TrackedTaskStatus::Running);
    guard_a.set_priority(TaskPriority::Interactive);
    guard_a.set_label("Reading metadata (promoted)");
    let snap = broker.tracked_tasks();
    assert_eq!(snap[0].id, guard_a.id());
    assert_eq!(snap[0].label.as_ref(), "Reading metadata (promoted)");

    assert!(broker.cancel_tracked_task(guard_a.id()));
    assert!(cancel_a.load(Ordering::Acquire));
    assert!(!broker.cancel_tracked_task(guard_b.id()));
    assert!(broker.tracked_tasks()[0].cancelled);

    drop(guard_a);
    drop(guard_b);
    drop(guard_c);
    assert!(broker.tracked_tasks().is_empty());
}

#[test]
fn shared_compute_pool_is_singleton_and_executes_parallel_work() {
    use rayon::prelude::*;
    let pool_a = crate::scheduler::shared_compute_pool();
    let pool_b = crate::scheduler::shared_compute_pool();
    assert!(std::ptr::eq(pool_a, pool_b));
    let sum: usize = pool_a.install(|| (1..=64).into_par_iter().sum());
    assert_eq!(sum, 2080);
}

#[test]
fn active_interactive_permit_gates_background_tiers_across_all_pools() {
    let broker = ResourceBroker::with_pool_config((8, 1), (4, 1), (6, 1), Duration::from_secs(60));
    let cancelled = Arc::new(AtomicBool::new(false));

    // Hold one Interactive RAW decode permit (leaving 6/6 DiskIo and 8/8 Cpu free).
    let interactive_raw = broker
        .acquire(
            ResourceKind::RawDecode,
            TaskPriority::Interactive,
            &cancelled,
        )
        .unwrap();

    // Visible foreground work must still admit immediately.
    let visible_disk = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Visible, &cancelled)
        .unwrap();
    drop(visible_disk);

    // NearViewport metadata/overscan work on DiskIo must pause while Interactive is active.
    let (tx, rx) = mpsc::channel();
    let bg_broker = broker.clone();
    let bg_cancelled = Arc::clone(&cancelled);
    let bg = thread::spawn(move || {
        let _permit = bg_broker
            .acquire(
                ResourceKind::DiskIo,
                TaskPriority::NearViewport,
                &bg_cancelled,
            )
            .unwrap();
        tx.send(()).unwrap();
    });
    wait_for_waiters(&broker, ResourceKind::DiskIo, 1);
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(60)))
            .is_err(),
        "NearViewport DiskIo must yield while an Interactive RAW decode is active"
    );

    // Dropping the Interactive permit must wake DiskIo immediately.
    let resumed_at = Instant::now();
    drop(interactive_raw);
    rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
        .expect("NearViewport waiter must resume once Interactive permit drops");
    assert!(
        resumed_at.elapsed() < scaled_budget(Duration::from_millis(250)),
        "background pool should wake promptly when Interactive work completes"
    );
    bg.join().unwrap();
}

#[test]
fn interactive_render_gates_export_and_maintenance_simultaneously() {
    let broker = ResourceBroker::with_pool_config((4, 1), (2, 1), (4, 1), Duration::from_secs(60));
    let admission = crate::scheduler::MaintenanceAdmission::new();
    broker.bind_maintenance_admission(&admission);
    let cancelled = Arc::new(AtomicBool::new(false));

    let interactive = broker
        .acquire(
            ResourceKind::RawDecode,
            TaskPriority::Interactive,
            &cancelled,
        )
        .unwrap();
    assert!(admission.is_foreground_blocked());

    let (tx, rx) = mpsc::channel();
    let export_broker = broker.clone();
    let export_cancelled = Arc::clone(&cancelled);
    let export_tx = tx.clone();
    let export_worker = thread::spawn(move || {
        let _permit = export_broker
            .acquire(
                ResourceKind::Cpu,
                TaskPriority::UserBatch,
                &export_cancelled,
            )
            .unwrap();
        export_tx.send("export").unwrap();
    });

    let maint_admission = admission.clone();
    let maint_cancelled = Arc::clone(&cancelled);
    let maint_tx = tx.clone();
    let maint_worker = thread::spawn(move || {
        let _ = maint_admission.run_maintenance(100, &maint_cancelled, || {
            maint_tx.send("maintenance").unwrap();
        });
    });

    wait_for_waiters(&broker, ResourceKind::Cpu, 1);
    assert!(
        rx.recv_timeout(scaled_budget(Duration::from_millis(60)))
            .is_err(),
        "neither export (UserBatch) nor maintenance may start while Interactive is active"
    );

    drop(interactive);
    let mut completed = vec![
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
        rx.recv_timeout(scaled_budget(Duration::from_secs(1)))
            .unwrap(),
    ];
    completed.sort();
    assert_eq!(completed, vec!["export", "maintenance"]);
    export_worker.join().unwrap();
    maint_worker.join().unwrap();
}

#[test]
fn thread_and_pool_spawns_stay_within_audited_allowlist() {
    const ALLOWED: &[&str] = &[
        "src/bin/lens_profile_calibrate.rs",
        "src/bin/people_resource_supervisor.rs",
        "src/catalog/mod.rs",
        "src/main.rs",
        "src/map/renderer.rs",
        "src/metadata/mod.rs",
        "src/rendering/pipeline/mod.rs",
        "src/scheduler/broker.rs",
        "src/scheduler/maintenance.rs",
        "src/scheduler/mod.rs",
        "src/sources/scanner/discover.rs",
        "src/sources/scanner/mock.rs",
        "src/sources/scanner/push/engine.rs",
        "src/sources/scanner/push/trigger.rs",
    ];
    const PATTERNS: &[&str] = &[
        "ThreadPoolBuilder::new",
        "thread::Builder::new",
        "thread::spawn(",
    ];

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_rs_files(&manifest_dir.join("src"), &mut files);
    let mut violations = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(manifest_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel.ends_with("tests.rs") || rel.contains("/tests/") || ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        let content = std::fs::read_to_string(&file).unwrap();
        // Strip inline `#[cfg(test)]` modules so unit tests don't trigger false positives.
        let prod = content.split("#[cfg(test)]").next().unwrap_or(&content);
        for pattern in PATTERNS {
            if prod.contains(pattern) {
                violations.push(format!("{rel} contains `{pattern}`"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Unaudited OS thread or Rayon pool spawns found outside allowlist (see AGENTS.md):\n{}",
        violations.join("\n")
    );
}

#[test]
fn reconfigure_parallelism_grows_and_shrinks_live_without_deadlocking_waiters() {
    let broker = ResourceBroker::for_parallelism(2, 1);
    let cancel = AtomicBool::new(false);

    // Hold the single RAW slot so a second RAW waiter blocks.
    let raw_hold = broker
        .acquire(ResourceKind::RawDecode, TaskPriority::Visible, &cancel)
        .expect("initial RAW permit");
    let broker_waiter = broker.clone();
    let (raw_admitted_tx, raw_admitted_rx) = mpsc::channel();
    let raw_waiter = thread::spawn(move || {
        let cancel = AtomicBool::new(false);
        let permit = broker_waiter
            .acquire(ResourceKind::RawDecode, TaskPriority::Visible, &cancel)
            .expect("RAW waiter admitted after live growth");
        let _ = raw_admitted_tx.send(());
        permit
    });
    let wait_deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while broker.snapshot().raw_decode.waiters == 0 && Instant::now() < wait_deadline {
        thread::yield_now();
    }
    assert_eq!(broker.snapshot().raw_decode.waiters, 1);

    // Growing capacity live wakes and admits the blocked RAW waiter immediately.
    broker.reconfigure_parallelism(8, 4);
    let snap = broker.snapshot();
    assert_eq!(snap.cpu.capacity, 8);
    assert_eq!(snap.raw_decode.capacity, 4);
    assert_eq!(snap.disk_io.capacity, 6);
    raw_admitted_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .expect("blocked RAW waiter must be admitted immediately on live growth");
    drop(raw_hold);
    let raw_waiter_permit = raw_waiter.join().unwrap();
    drop(raw_waiter_permit);

    // Hold 4 CPU permits, then shrink capacity to 2 while a 3-unit waiter is
    // queued. Once the 4 permits drain, the 3-unit waiter must clamp to the
    // live capacity (2) and succeed instead of deadlocking.
    let cpu_permits: Vec<_> = (0..4)
        .map(|_| {
            broker
                .acquire(ResourceKind::Cpu, TaskPriority::Visible, &cancel)
                .expect("CPU permit")
        })
        .collect();
    broker.reconfigure_parallelism(2, 1);
    assert_eq!(broker.snapshot().cpu.capacity, 2);
    assert_eq!(broker.snapshot().cpu.active, 4);

    let broker_multi = broker.clone();
    let (multi_tx, multi_rx) = mpsc::channel();
    let multi_waiter = thread::spawn(move || {
        let cancel = AtomicBool::new(false);
        let permit = broker_multi
            .acquire_units(ResourceKind::Cpu, 3, TaskPriority::Interactive, &cancel)
            .expect("multi-unit waiter must clamp to live capacity");
        let _ = multi_tx.send(());
        drop(permit);
    });
    let wait_deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while broker.snapshot().cpu.waiters == 0 && Instant::now() < wait_deadline {
        thread::yield_now();
    }
    drop(cpu_permits);
    multi_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .expect("multi-unit waiter must not deadlock after live capacity shrink");
    multi_waiter.join().unwrap();
    assert_eq!(broker.snapshot().cpu.active, 0);
}
